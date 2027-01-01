//! A follower whose files fail it (READ-6): a read that fails, and a file another one takes the place of, at every
//! operation in turn, while the writer writes on. What it hands out is of one file, every block once and in order, and
//! an error it can't go on after is told once.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use ww_tape::{Integrity, PieceTapes, TapeReader};
use ww_tape_fs::follow::{
    ChainFiles, ChainFollower, Ended, FollowError, FollowFrom, FollowStart, FollowWake,
    FollowedFile, LocalChain,
};

use crate::follow::walk;
use crate::groups::closes_and_groups;
use crate::pieces::scratch;

/// Most bytes one read gives: a walk makes many.
const READ: usize = 16 << 10;
/// Bytes the writer adds at each operation of the follower.
const STEP: usize = 1500;
/// The kinds of error a read fails with.
const KINDS: [ErrorKind; 9] = [
    ErrorKind::Other,
    ErrorKind::WouldBlock,
    ErrorKind::TimedOut,
    ErrorKind::NotConnected,
    ErrorKind::NotFound,
    ErrorKind::PermissionDenied,
    ErrorKind::UnexpectedEof,
    ErrorKind::Interrupted,
    ErrorKind::InvalidData,
];

/// A block as a follower hands it out: its offset and its bytes.
type Blocks = Vec<(u64, Vec<u8>)>;

/// Two recordings of a chain in one file at `integrity`, closed, with groups of puts. Their blocks lie at the same
/// offsets, with the same numbers and sessions.
fn tapes(integrity: Integrity) -> &'static [Vec<u8>; 2] {
    static FULL: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
    static NONE: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
    let tapes = match integrity {
        Integrity::None => &NONE,
        _ => &FULL,
    };
    tapes.get_or_init(|| [0, 1].map(|seed| closes_and_groups(seed, integrity)))
}

/// A recording the writer has written in part.
struct Growing {
    file: File,
    bytes: &'static [u8],
    at: usize,
}

impl Growing {
    fn create(path: &Path, bytes: &'static [u8], at: usize) -> Self {
        let mut file = File::create(path).unwrap();
        file.write_all(&bytes[..at]).unwrap();
        Self { file, bytes, at }
    }

    /// Write on; false once the recording is whole.
    fn grow(&mut self) -> bool {
        let to = self.bytes.len().min(self.at + STEP);
        self.file.write_all(&self.bytes[self.at..to]).unwrap();
        let grew = to > self.at;
        self.at = to;
        grew
    }
}

/// Which reads fail.
#[derive(Copy, Clone, Debug)]
enum Fail {
    Never,
    Once(u64),
    Every(u64),
}

/// What takes the file's place.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Swap {
    /// The other recording.
    Other,
    /// The same recording, in a file of its own.
    Copy,
}

/// What happens to the files, and how far it is.
struct World {
    path: PathBuf,
    tapes: &'static [Vec<u8>; 2],
    /// The recordings written on, the one at the path last.
    growing: RefCell<Vec<Growing>>,
    /// Operations of the follower, and the one the swap comes before.
    operations: Cell<u64>,
    swap: Option<(u64, Swap)>,
    /// Whether an open file tells that it was replaced.
    tells: bool,
    generation: Cell<u32>,
    reads: Cell<u64>,
    fail: Fail,
    kind: ErrorKind,
    failed: Cell<u64>,
}

impl World {
    /// An operation of the follower begins: the writer writes on, and the swap comes when it is its turn.
    fn step(&self) {
        let n = self.operations.get();
        self.operations.set(n + 1);
        self.grow();
        if let Some((at, swap)) = self.swap
            && at == n
        {
            self.replace(swap);
        }
    }

    fn grow(&self) -> bool {
        let mut grew = false;
        for g in self.growing.borrow_mut().iter_mut() {
            grew |= g.grow();
        }
        grew
    }

    fn replace(&self, swap: Swap) {
        let (bytes, at) = match swap {
            Swap::Other => (&self.tapes[1], self.tapes[1].len() / 2),
            Swap::Copy => (&self.tapes[0], self.growing.borrow()[0].at),
        };
        let next = self.path.with_extension("next");
        let new = Growing::create(&next, bytes, at);
        std::fs::rename(&next, &self.path).unwrap();
        self.growing.borrow_mut().push(new);
        self.generation.set(self.generation.get() + 1);
    }

    fn fails(&self) -> bool {
        let n = self.reads.get();
        self.reads.set(n + 1);
        let fails = match self.fail {
            Fail::Never => false,
            Fail::Once(at) => n == at,
            Fail::Every(nth) => n % nth == nth - 1,
        };
        self.failed.set(self.failed.get() + u64::from(fails));
        fails
    }
}

/// The chain of one file of a [World], on this machine's file system.
struct Files {
    local: LocalChain,
    world: Rc<World>,
}

struct Opened {
    file: File,
    world: Rc<World>,
    generation: u32,
}

impl ChainFiles for Files {
    type File = Opened;
    type Wake = FollowWake;

    fn tapes(&self) -> PieceTapes {
        self.local.tapes()
    }

    fn pieces(&self) -> io::Result<Vec<u64>> {
        self.world.step();
        self.local.pieces()
    }

    fn open(&mut self, piece: u64) -> io::Result<Opened> {
        self.world.step();
        Ok(Opened {
            file: self.local.open(piece)?,
            generation: self.world.generation.get(),
            world: self.world.clone(),
        })
    }

    fn wake(&self) -> FollowWake {
        self.local.wake()
    }
}

impl FollowedFile for Opened {
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.world.step();
        if self.world.fails() {
            return Err(self.world.kind.into());
        }
        let n = buf.len().min(READ);
        self.file.read_some(offset, &mut buf[..n])
    }

    fn is_replaced(&self) -> bool {
        self.world.tells && self.world.generation.get() != self.generation
    }
}

/// A run of a follower over the files of a [World] until the writer is done and nothing more comes.
#[derive(Debug, Default)]
struct Ran {
    blocks: Blocks,
    /// The reads told as failed, by kind.
    failed: Vec<ErrorKind>,
    replaced: bool,
    operations: u64,
    reads: u64,
    fails: u64,
}

#[derive(Copy, Clone)]
struct Plan {
    swap: Option<(u64, Swap)>,
    tells: bool,
    fail: Fail,
    kind: ErrorKind,
    /// Start from a point a reader of the first recording found.
    from: bool,
    integrity: Integrity,
}

const QUIET: Plan = Plan {
    swap: None,
    tells: false,
    fail: Fail::Never,
    kind: ErrorKind::Other,
    from: false,
    integrity: Integrity::Full,
};

/// Where a reader of half of the first recording found that a follower may start.
fn from(integrity: Integrity) -> FollowFrom {
    let whole = &tapes(integrity)[0];
    let half = &whole[..whole.len() / 2];
    let reader = TapeReader::open(half).unwrap();
    (0..reader.pieces().len())
        .rev()
        .find_map(|i| FollowFrom::after_close(&reader, i).unwrap())
        .expect("a closed piece in the first half")
}

fn run(dir: &Path, plan: &Plan) -> Ran {
    let path = dir.join("chain.wwt");
    let tapes = tapes(plan.integrity);
    let half = tapes[0].len() / 2;
    let world = Rc::new(World {
        growing: RefCell::new(vec![Growing::create(&path, &tapes[0], half)]),
        tapes,
        operations: Cell::new(0),
        swap: plan.swap,
        tells: plan.tells,
        generation: Cell::new(0),
        reads: Cell::new(0),
        fail: plan.fail,
        kind: plan.kind,
        failed: Cell::new(0),
        path: path.clone(),
    });
    let files = Files {
        local: LocalChain::new(&path, PieceTapes::One),
        world: world.clone(),
    };
    let mut f = if plan.from {
        ChainFollower::over_from(files, from(plan.integrity), Duration::ZERO)
    } else {
        ChainFollower::over(files, FollowStart::First, Duration::ZERO)
    }
    .unwrap();
    let (mut ran, mut looked) = (Ran::default(), false);
    for _ in 0..100_000 {
        match f.try_next() {
            Ok(Some(b)) => {
                assert!(!ran.replaced, "no block after the chain ended");
                ran.blocks.push((b.offset, b.block.into_bytes()));
            }
            // the last look may have been before the last write
            Ok(None) if world.grow() || !std::mem::replace(&mut looked, true) => {}
            Ok(None) => {
                assert!(
                    f.is_closed() || ran.replaced,
                    "the whole recording is there"
                );
                ran.operations = world.operations.get();
                ran.reads = world.reads.get();
                ran.fails = world.failed.get();
                return ran;
            }
            Err(FollowError::Io(e)) => {
                looked = false;
                ran.failed.push(e.kind());
            }
            Err(FollowError::Replaced { piece: 0 }) => {
                assert!(!ran.replaced, "told once");
                assert_eq!(f.ended(), Some(Ended::Replaced { piece: 0 }));
                ran.replaced = true;
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("the follow never ends: {} blocks", ran.blocks.len());
}

/// A read that fails, each in turn and with every kind of error, costs no block: the next call makes it again.
#[test]
fn a_read_that_fails_costs_no_block() {
    let dir = scratch("follow-faults-once");
    let want = walk(&tapes(Integrity::Full)[0]);
    let quiet = run(&dir, &QUIET);
    assert!(quiet.blocks == want, "the whole recording");
    assert!(quiet.reads > 50, "{} reads", quiet.reads);
    let once = (0..quiet.reads).map(Fail::Once);
    for fail in once.chain([20, 50].map(Fail::Every)) {
        for kind in KINDS {
            let plan = Plan {
                fail,
                kind,
                ..QUIET
            };
            let ran = run(&dir, &plan);
            assert!(ran.blocks == want, "{fail:?} {kind:?}");
            // an error of bytes that may come later waits until the blocks before them are handed out
            if kind == ErrorKind::Other {
                assert_eq!(
                    ran.failed.len() as u64,
                    ran.fails,
                    "{fail:?}: each told once"
                );
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file renamed over the one followed, before each operation in turn: every block handed out is of one of the two.
/// A file that doesn't tell of it is read on to its end, the blocks held back included.
#[test]
fn a_file_renamed_over_is_not_mixed_in() {
    let dir = scratch("follow-faults-renamed");
    let [old, new] = tapes(Integrity::Full).each_ref().map(|t| walk(t));
    let quiet = run(&dir, &QUIET);
    let mut starts = [0; 2];
    for n in 0..quiet.operations {
        let swap = Some((n, Swap::Other));
        let ran = run(&dir, &Plan { swap, ..QUIET });
        assert!(!ran.replaced, "operation {n}: the open file is read on");
        let of_new = ran.blocks == new;
        assert!(of_new || ran.blocks == old, "operation {n}: of one file");
        starts[usize::from(of_new)] += 1;
    }
    assert!(starts.iter().all(|s| *s > 0), "{starts:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// As [a_file_renamed_over_is_not_mixed_in] over files that tell: the follower hands out blocks of the old file, then
/// says once that it was replaced. Where the new file holds the same recording, it goes on there.
#[test]
fn a_file_that_tells_it_was_replaced_ends_the_chain_or_goes_on() {
    let dir = scratch("follow-faults-told");
    for integrity in [Integrity::Full, Integrity::None] {
        let [old, new] = tapes(integrity).each_ref().map(|t| walk(t));
        let plan = Plan {
            tells: true,
            integrity,
            ..QUIET
        };
        let mut ended = 0;
        for n in 0..run(&dir, &plan).operations {
            let swap = Some((n, Swap::Other));
            let ran = run(&dir, &Plan { swap, ..plan });
            let of_new = ran.blocks == new;
            let of_old = if ran.replaced {
                old.starts_with(&ran.blocks) && !ran.blocks.is_empty()
            } else {
                ran.blocks == old
            };
            assert!(of_new || of_old, "{integrity:?} {n}: of one file");
            ended += u32::from(ran.replaced);
            let swap = Some((n, Swap::Copy));
            let ran = run(&dir, &Plan { swap, ..plan });
            let is_whole = !ran.replaced && ran.blocks == old;
            assert!(is_whole, "{integrity:?} {n}: a copy is read on");
        }
        assert!(ended > 10, "{ended}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A follower that starts where a reader left off reads on only in the reader's file: with another one in its place
/// before it opened, its first call says so and no block comes.
#[test]
fn a_start_after_a_readers_point_is_checked() {
    let dir = scratch("follow-faults-from");
    for integrity in [Integrity::Full, Integrity::None] {
        let at = from(integrity).offset();
        let mut old = walk(&tapes(integrity)[0]);
        old.retain(|(offset, _)| *offset >= at);
        assert_ne!(old, []);
        let plan = Plan {
            from: true,
            integrity,
            ..QUIET
        };
        let quiet = run(&dir, &plan);
        assert!(quiet.blocks == old, "{} blocks", quiet.blocks.len());
        let mut refused = 0;
        for n in 0..quiet.operations {
            for tells in [false, true] {
                let swap = Some((n, Swap::Other));
                let ran = run(
                    &dir,
                    &Plan {
                        swap,
                        tells,
                        ..plan
                    },
                );
                let of_old = if ran.replaced {
                    old.starts_with(&ran.blocks)
                } else {
                    ran.blocks == old
                };
                assert!(
                    of_old,
                    "{integrity:?} {n} {tells} {}: of the reader's file",
                    ran.replaced
                );
                refused += u32::from(ran.replaced && ran.blocks.is_empty());
            }
        }
        assert!(refused > 0, "a swap before the opening");
        for n in 0..quiet.reads {
            let fail = Fail::Once(n);
            let ran = run(&dir, &Plan { fail, ..plan });
            assert!(ran.blocks == old, "{integrity:?} read {n}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A wait on a chain that ended returns at once: nothing more comes.
#[test]
fn a_wait_after_the_end_returns() {
    let dir = scratch("follow-faults-wait");
    let path = dir.join("chain.wwt");
    std::fs::write(&path, &tapes(Integrity::Full)[1]).unwrap();
    let local = LocalChain::new(&path, PieceTapes::One);
    let poll = Duration::from_secs(3600);
    let mut f = ChainFollower::over_from(local, from(Integrity::Full), poll).unwrap();
    assert!(matches!(
        f.wait_next(),
        Err(FollowError::Replaced { piece: 0 })
    ));
    assert!(f.wait_next().unwrap().is_none());
    assert!(f.wait_next_for(poll).unwrap().is_none());
    assert!(smol::block_on(f.wait_next_async()).unwrap().is_none());
    assert_eq!(f.ended(), Some(Ended::Replaced { piece: 0 }));
    std::fs::remove_dir_all(&dir).unwrap();
}
