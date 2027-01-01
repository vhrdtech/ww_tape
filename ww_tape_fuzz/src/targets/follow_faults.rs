//! A follower whose files fail it (READ-6): reads, opens and lists that fail with every kind of error, short reads, files
//! replaced by another recording or a copy, older pieces removed, while the writer writes on. It never panics; what
//! it hands out of a piece is of one recording, each block once, in order and none left out; an error that ends the
//! chain is told once; and it comes to the end of what is there.
//!
//! Input: a mode byte (bit 0 a file per piece; bit 1 files that tell they were replaced; bit 2 a start after the first
//! close, in a chain of one file; bits 3 to 4 the pieces' level: 0 Full, 1 CrcOnly, 2 and 3 None), then a byte per
//! operation of the follower. Its bits 0 to 2 say what happens before the operation, bits 3 to 7 (`n`) how: 0 nothing,
//! 1 it fails with error kind `n`, 2 it reads at most `8 n + 1` bytes, 3 the other recording takes the place with
//! `n` 32nds written, 4 a copy does, 5 the oldest piece is removed, 6 and 7 the writer writes `64 n` bytes. After the
//! last byte the writer writes 4096 bytes at each operation.

use std::cell::{Cell, RefCell};
use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use ww_tape::{
    Definitions, GroupItem, GroupPut, Integrity, MemPieces, PieceChain, PieceTapes, TapeReader,
};
use ww_tape_fs::follow::{
    ChainFiles, ChainFollower, ChainWake, Ended, FollowError, FollowFrom, FollowStart, Followed,
    FollowedFile, TaskWake,
};

use super::resume::{chain_options, chunk, level, track};
use crate::hostile::{runs_blocks, runs_item, state_definitions, state_records};

/// Rounds of blocks in a recording: a group of puts, a records block and a chunk each, and a close after every other.
const ROUNDS: u64 = 8;
/// Recordings that take each other's place.
const SEEDS: u64 = 2;
/// Bytes the writer writes at an operation once the input is used up.
const STEP: usize = 4096;
/// Most calls of a follower: more than its blocks, the input's operations and the writer's steps together.
const CALLS_MAX: usize = 100_000;
const KINDS: [ErrorKind; 10] = [
    ErrorKind::Other,
    ErrorKind::WouldBlock,
    ErrorKind::TimedOut,
    ErrorKind::NotConnected,
    ErrorKind::NotFound,
    ErrorKind::PermissionDenied,
    ErrorKind::UnexpectedEof,
    ErrorKind::Interrupted,
    ErrorKind::InvalidData,
    ErrorKind::ConnectionReset,
];

/// The files of a recording, and the places of their blocks.
struct Recording {
    files: Vec<Vec<u8>>,
    blocks: Vec<Vec<(u64, usize)>>,
    len: usize,
}

/// A closed chain of `tapes` at `level`. The blocks of two seeds lie at the same places with the same numbers and
/// sessions, and hold other items.
fn record(tapes: PieceTapes, level: Integrity, seed: u64) -> Recording {
    let store = MemPieces::new();
    let options = ww_tape::ChainOptions {
        tapes,
        ..chain_options(false, level)
    };
    let owner = ww_tape::piece::OwnerId([1; 32]);
    let mut c = PieceChain::create_on(store.clone(), owner, 0, &[], options).expect("a chain");
    let (mut defs, on): (Definitions, _) = state_definitions(None);
    let events = defs
        .define_track(track(1, on.clock))
        .expect("the track holds");
    for round in 0..ROUNDS {
        let k = (seed * ROUNDS + round) as i64;
        let items = [0, 1].map(|t| runs_item(k, t, 40));
        let puts = [0, 1].map(|t| GroupPut {
            track: on.states[t],
            ticks: k,
            item: GroupItem::State(&items[t]),
        });
        c.put_group(&defs, &puts).expect("a group");
        let w = c.writer().expect("a chain writing");
        let id = w.next_id();
        w.write_block(&defs, &state_records(id, on, k))
            .expect("a records block");
        let (mut head, mut starts) = chunk(0, events, round);
        // the starts are multiples of 4: each `seed` ticks later
        for start in starts.chunks_mut(8) {
            start[0] |= seed as u8;
        }
        for tick in [
            &mut head.first_tick,
            &mut head.last_tick,
            &mut head.latest_end,
        ] {
            *tick += seed as i64;
        }
        let spec = ww_tape::ColumnSpec {
            kind: ww_tape::ColumnKind::Starts,
            codec: ww_tape::Codec::RAW,
            param: 0,
            len: starts.len(),
        };
        c.write_chunk(&defs, &head, &[(spec, &starts)])
            .expect("a chunk");
        if round % 2 == 1 {
            c.cut_now(&defs).expect("a cut");
        }
    }
    c.close().expect("a chain closes");
    let keys = store.keys().expect("memory");
    let files: Vec<Vec<u8>> = keys
        .iter()
        .map(|k| {
            let tape = store.get(k).expect("memory").expect("the tape");
            tape.to_vec().expect("the bytes")
        })
        .collect();
    let blocks = files
        .iter()
        .map(|f| {
            let blocks = runs_blocks(f).into_iter();
            blocks.map(|(at, len, _)| (at as u64, len)).collect()
        })
        .collect();
    Recording {
        len: files.iter().map(Vec::len).sum(),
        files,
        blocks,
    }
}

/// The recordings of `tapes` at `level`, made once.
fn recordings(tapes: PieceTapes, level: Integrity) -> &'static [Recording] {
    static MADE: [OnceLock<Vec<Recording>>; 6] = [const { OnceLock::new() }; 6];
    let at = match level {
        Integrity::Full => 0,
        Integrity::CrcOnly => 1,
        Integrity::None => 2,
    };
    let made = &MADE[2 * at + usize::from(tapes == PieceTapes::Each)];
    made.get_or_init(|| (0..SEEDS).map(|s| record(tapes, level, s)).collect())
}

/// The files at the chain's path at one time: of recording `seed`, `written` bytes of it there, those before piece
/// `first` removed.
struct Disk {
    seed: usize,
    written: Cell<usize>,
    first: Cell<usize>,
}

struct World<'a> {
    recordings: &'static [Recording],
    tells: bool,
    /// The newest is at the path; the older ones are read by who has them open.
    disks: RefCell<Vec<Rc<Disk>>>,
    input: Cell<&'a [u8]>,
}

impl World<'_> {
    /// An operation of the follower: what the input says happens first. The most bytes it reads.
    fn step(&self) -> io::Result<usize> {
        let Some((op, rest)) = self.input.get().split_first() else {
            self.write(STEP);
            return Ok(usize::MAX);
        };
        self.input.set(rest);
        let n = usize::from(op >> 3);
        match op & 7 {
            0 => {}
            1 => return Err(KINDS[n % KINDS.len()].into()),
            2 => return Ok(8 * n + 1),
            3 => {
                let seed = (self.now().seed + 1) % self.recordings.len();
                self.replace(seed, self.recordings[seed].len * n / 32);
            }
            4 => {
                let now = self.now();
                self.replace(now.seed, now.written.get());
            }
            5 => {
                // the newest piece there stays
                let now = self.now();
                let is_next_there = self.there(&now, now.first.get() + 1).is_some();
                now.first.set(now.first.get() + usize::from(is_next_there));
            }
            _ => self.write(64 * n),
        }
        Ok(usize::MAX)
    }

    fn now(&self) -> Rc<Disk> {
        let disks = self.disks.borrow();
        disks.last().expect("the first disk stays").clone()
    }

    fn replace(&self, seed: usize, written: usize) {
        let first = Cell::new(0);
        let written = Cell::new(written);
        let disk = Disk {
            seed,
            written,
            first,
        };
        self.disks.borrow_mut().push(Rc::new(disk));
    }

    fn write(&self, n: usize) {
        for d in self.disks.borrow().iter() {
            d.written
                .set(self.recordings[d.seed].len.min(d.written.get() + n));
        }
    }

    /// Whether the newest files are whole.
    fn is_written(&self) -> bool {
        let now = self.now();
        now.written.get() == self.recordings[now.seed].len
    }

    /// The bytes of piece file `piece` of `disk` written so far, removed or not; None before its first.
    fn there(&self, disk: &Disk, piece: usize) -> Option<&'static [u8]> {
        let files = &self.recordings[disk.seed].files;
        let before: usize = files.get(..piece)?.iter().map(Vec::len).sum();
        let n = disk.written.get().checked_sub(before).filter(|n| *n > 0)?;
        let file = files.get(piece)?;
        file.get(..n.min(file.len()))
    }
}

struct Files<'a>(Rc<World<'a>>, PieceTapes);

struct Opened<'a> {
    world: Rc<World<'a>>,
    disk: Rc<Disk>,
    piece: usize,
}

/// No wait: the target never waits.
struct NoWake;

impl ChainWake for NoWake {
    fn watches(&self) -> bool {
        false
    }
    fn wait(&self, _: Duration) {}
    fn for_task(&self) -> io::Result<Option<TaskWake>> {
        Ok(None)
    }
}

impl<'a> ChainFiles for Files<'a> {
    type File = Opened<'a>;
    type Wake = NoWake;

    fn tapes(&self) -> PieceTapes {
        self.1
    }

    fn pieces(&self) -> io::Result<Vec<u64>> {
        self.0.step()?;
        let now = self.0.now();
        let there = (now.first.get()..).take_while(|p| self.0.there(&now, *p).is_some());
        Ok(there.map(|p| p as u64).collect())
    }

    fn open(&mut self, piece: u64) -> io::Result<Opened<'a>> {
        self.0.step()?;
        let disk = self.0.now();
        let piece = usize::try_from(piece).map_err(io::Error::other)?;
        if piece < disk.first.get() || self.0.there(&disk, piece).is_none() {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(Opened {
            world: self.0.clone(),
            disk,
            piece,
        })
    }

    fn wake(&self) -> NoWake {
        NoWake
    }
}

impl FollowedFile for Opened<'_> {
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let most = self.world.step()?;
        // files that tell of a change lose the bytes of a removed one, as another machine's do
        if self.world.tells && self.piece < self.disk.first.get() {
            return Err(ErrorKind::NotFound.into());
        }
        let bytes = self.world.there(&self.disk, self.piece).unwrap_or_default();
        let from = usize::try_from(offset).map_err(io::Error::other)?;
        let bytes = bytes.get(from..).unwrap_or_default();
        let n = bytes.len().min(buf.len()).min(most);
        buf[..n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn is_replaced(&self) -> bool {
        self.world.tells && !Rc::ptr_eq(&self.disk, &self.world.now())
    }
}

/// What a follower handed out of the piece it is in.
struct Piece {
    at: u64,
    /// For each recording, whether every block so far is its
    may_be: Vec<bool>,
    /// Blocks handed out, and those before the start
    blocks: usize,
}

/// The piece and block a follower is at, checked against the recordings.
struct Reached {
    recordings: &'static [Recording],
    piece: Option<Piece>,
    /// The pieces told as removed
    removed: Vec<u64>,
}

impl Reached {
    /// Take the next block handed out: the next one of its piece, in every recording the piece may still be of.
    fn take(&mut self, f: &Followed) {
        if self.piece.as_ref().is_none_or(|p| p.at != f.piece) {
            self.leave();
            let before = self.piece.as_ref().map(|p| p.at);
            assert!(before.is_none_or(|b| b < f.piece), "pieces come in order");
            self.piece = Some(Piece {
                at: f.piece,
                may_be: vec![true; self.recordings.len()],
                blocks: 0,
            });
        }
        let p = self.piece.as_mut().expect("set above");
        let at = p.at as usize;
        for (r, may_be) in self.recordings.iter().zip(&mut p.may_be) {
            let block = r.blocks[at].get(p.blocks).map(|(offset, len)| {
                let from = *offset as usize;
                (*offset, &r.files[at][from..from + len])
            });
            *may_be &= block == Some((f.offset, f.block.bytes()));
        }
        let of_one = p.may_be.iter().any(|m| *m);
        assert!(
            of_one,
            "block {} of piece {at}, at {}, is the next of no recording",
            p.blocks, f.offset
        );
        p.blocks += 1;
    }

    /// The follower goes on past the piece it is in: every block of it came, unless it was told as removed.
    fn leave(&self) {
        let Some(p) = &self.piece else {
            return;
        };
        let at = p.at as usize;
        let mut of = self.recordings.iter().zip(&p.may_be);
        let is_whole = of.any(|(r, may_be)| *may_be && r.blocks[at].len() == p.blocks);
        assert!(
            is_whole || self.removed.contains(&p.at),
            "piece {at} is left after {} blocks",
            p.blocks
        );
    }
}

pub fn follow_faults(data: &[u8]) {
    let (mode, input) = data.split_first().map_or((0, data), |(m, r)| (*m, r));
    let tapes = match mode & 1 {
        0 => PieceTapes::One,
        _ => PieceTapes::Each,
    };
    let recordings = recordings(tapes, level(mode));
    let world = Rc::new(World {
        recordings,
        tells: mode & 2 != 0,
        disks: RefCell::new(vec![]),
        input: Cell::new(input),
    });
    world.replace(0, recordings[0].len / 2);
    let files = Files(world.clone(), tapes);
    let mut reached = Reached {
        recordings,
        piece: None,
        removed: vec![],
    };
    let mut f = if mode & 4 != 0 && tapes == PieceTapes::One {
        let reader = TapeReader::open(&recordings[0].files[0][..]).expect("a chain opens");
        let from = FollowFrom::after_close(&reader, 0)
            .expect("memory reads")
            .expect("a closed piece");
        let before = recordings[0].blocks[0].iter();
        reached.piece = Some(Piece {
            at: 0,
            may_be: (0..recordings.len()).map(|seed| seed == 0).collect(),
            blocks: before.take_while(|(at, _)| *at < from.offset()).count(),
        });
        ChainFollower::over_from(files, from, Duration::ZERO)
    } else {
        ChainFollower::over(files, FollowStart::First, Duration::ZERO)
    }
    .expect("nothing is read yet");
    let mut quiet = 0;
    for _ in 0..CALLS_MAX {
        match f.try_next() {
            Ok(Some(b)) => {
                quiet = 0;
                reached.take(&b);
            }
            Ok(None) if world.input.get().is_empty() && world.is_written() => {
                quiet += 1;
                // the last look may have begun before the last write, and one before it may pass over a piece
                if quiet > 2 {
                    assert_eq!(f.ended(), None, "nothing ended the chain");
                    assert!(f.is_closed(), "the end of what is there");
                    reached.leave();
                    return;
                }
            }
            Ok(None) => {}
            Err(FollowError::Io(_)) => quiet = 0,
            Err(FollowError::Removed { piece }) => {
                assert!(!reached.removed.contains(&piece), "told once");
                reached.removed.push(piece);
            }
            Err(FollowError::Replaced { piece }) => {
                let is_new = world.disks.borrow().iter().any(|d| d.seed != 0);
                assert!(is_new, "a copy is gone on in");
                for _ in 0..3 {
                    assert_eq!(f.ended(), Some(Ended::Replaced { piece }), "says why");
                    assert!(f.try_next().is_ok_and(|b| b.is_none()), "told once");
                }
                return;
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("the follower never comes to the end");
}
