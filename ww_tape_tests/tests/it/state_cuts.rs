//! The keys of a chain read again after each order of put, crash, close, resume and cut: the newest value, read whole,
//! never an older one (TRACK-5, TRACK-8).
//!
//! A sequence is a text: a letter puts itself as the value of the one key with a record in one group, a digit is put as
//! the key's value alone, `.` puts a record alone, `C` cuts, `L` leaves the writer without a close and resumes, `R`
//! closes and resumes, `X` removes every piece but the last, `H` the one before the last. The chain was closed once before it starts.
//!
//! `data_v2/stale-carry` holds the tapes ww_tape 0.35.0 wrote for four sequences, three of them with the older value
//! carried as whole. The files `no-carry` there are those it closed after a crash took the carry of the last cut: `aCLR`,
//! `aCLR.`, `aCLR..` and `aCLR.R` in one tape, `aCbCLR` in a tape per piece.

use std::path::Path;

use ww_tape::index::{IndexEntry, StateEntry};
use ww_tape::reader::ByteSource;
use ww_tape::writer::{InputError, RemovedRefusal, WriteError};
use ww_tape::{
    Block, Definitions, FLAG_GROUP, FLAG_WITH_NEXT, GroupPut, MemPiece, MemPieces, OwnerId,
    PieceChain, PieceTapes, StatePolicy, TapeReader, TapeSink, TrackNum, TrackRepeat, TrackSpec,
    TrackStart,
};

use crate::keyed_carry::boundaries;
use crate::order_clock::{column, options, rows};

const OWNER: OwnerId = OwnerId([0x5c; 32]);

struct Tape {
    mem: MemPieces,
    chain: PieceChain<MemPieces>,
    per: PieceTapes,
    defs: Definitions,
    record: TrackNum,
    keyed: TrackNum,
    tick: i64,
}

impl Tape {
    fn new(per: PieceTapes) -> Self {
        let mem = MemPieces::new();
        let chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(per)).unwrap();
        let mut defs = Definitions::new();
        let clock = defs.define_clock(rows()).unwrap();
        let mut track = |name, repeat| {
            let spec = TrackSpec {
                repeat,
                ..column(clock, name, None)
            };
            defs.define_track(spec).unwrap()
        };
        let record = track("edits", TrackRepeat::State(StatePolicy::DEFAULT));
        let keyed = track("parts", TrackRepeat::Keyed(StatePolicy::DEFAULT));
        let tape = Self {
            mem,
            chain,
            per,
            defs,
            record,
            keyed,
            tick: 0,
        };
        tape.act('R')
    }

    /// Go on in the tapes `names` of `data_v2/stale-carry`, a piece each when there are several.
    fn stored(names: &[&str]) -> Self {
        Self::stored_with(names, |_, _| {})
    }

    /// [Self::stored] with the bytes of each tape changed by `change`, given its place.
    fn stored_with(names: &[&str], change: impl Fn(u64, &mut Vec<u8>)) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/data_v2/stale-carry");
        let per = match names {
            [_] => PieceTapes::One,
            _ => PieceTapes::Each,
        };
        let mem = MemPieces::new();
        for (key, name) in (0..).zip(names) {
            let mut sink = match per {
                PieceTapes::One => mem.create_whole(&key),
                PieceTapes::Each => mem.create(&key),
            }
            .unwrap();
            let mut bytes = std::fs::read(dir.join(name)).unwrap();
            change(key, &mut bytes);
            sink.write_all(&bytes).unwrap();
            sink.close().unwrap();
        }
        let (chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, options(per)).unwrap();
        // the definitions, their numbers and the options are those of every sequence
        Self {
            mem,
            chain,
            tick: 100,
            ..Self::new(per)
        }
    }

    fn act(mut self, act: char) -> Self {
        match act {
            'R' | 'L' => {
                if act == 'R' {
                    self.chain.close().unwrap();
                } else {
                    drop(self.chain);
                }
                let mem = self.mem.clone();
                let (chain, _) = PieceChain::resume_on(mem, OWNER, 0, options(self.per)).unwrap();
                self.chain = chain;
            }
            'C' => {
                self.chain.cut_now(&self.defs).unwrap();
            }
            'X' => {
                let seqs: Vec<u64> = (self.chain.closed().iter())
                    .map(|c| c.piece.ident.unwrap().seq)
                    .collect();
                assert!(self.chain.remove(&seqs).unwrap().is_none());
            }
            'H' => {
                let before = self.chain.seq() - 1;
                assert!(self.chain.remove(&[before]).unwrap().is_none());
            }
            '0'..='9' => {
                self.tick += 1;
                let value = [act as u8];
                (self.chain)
                    .put_key(&self.defs, self.keyed, self.tick, b"key", &value)
                    .unwrap();
            }
            value => {
                self.tick += 1;
                let (tick, text) = (self.tick, format!("edit {}", self.tick));
                let value = value.to_string();
                let puts = [
                    GroupPut::key(self.keyed, tick, b"key", value.as_bytes()),
                    GroupPut::state(self.record, tick, text.as_bytes()),
                ];
                let from = usize::from(value == ".");
                self.chain.put_group(&self.defs, &puts[from..]).unwrap();
            }
        }
        self
    }

    /// The newest piece.
    fn last(&self) -> TapeReader<MemPiece> {
        let tape = match self.per {
            PieceTapes::Each => self.chain.seq(),
            PieceTapes::One => 0,
        };
        TapeReader::open(self.mem.get(&tape).unwrap().unwrap()).unwrap()
    }

    /// The items the newest piece's carry holds, with the state entries that list them, and its head's rows.
    fn carry(&self) -> (Vec<StateEntry>, Vec<TrackStart>) {
        let r = self.last();
        let i = r.pieces().len() - 1;
        let bytes = Self::bytes_of(&r, i);
        let ends = boundaries(&bytes);
        let mut entries = vec![];
        for pair in ends.windows(2).skip(1) {
            let b = Block::read(&bytes[pair[0]..pair[1]]).unwrap();
            if b.flags & (FLAG_WITH_NEXT | FLAG_GROUP) != FLAG_WITH_NEXT {
                break;
            }
            let own = IndexEntry::all_of_block(pair[0] as u64, &b);
            entries.extend(own.iter().filter_map(IndexEntry::state));
        }
        (entries, r.head(i).unwrap().head.clone().unwrap().1)
    }

    fn bytes_of(r: &TapeReader<MemPiece>, i: usize) -> Vec<u8> {
        let p = &r.pieces()[i];
        let mut bytes = vec![0; usize::try_from(p.end - p.start).unwrap()];
        r.source().read_at(p.start, &mut bytes).unwrap();
        bytes
    }

    /// The key's value in the newest piece and whether its keys are whole.
    fn newest(&self) -> (Option<char>, bool) {
        let r = self.last();
        let keys = r.keys_at(r.pieces().len() - 1, self.keyed, b"", u64::MAX);
        let keys = keys.unwrap();
        let value = keys.items.values().next();
        let value = value.map(|s| char::from(s.keyed().unwrap().value.unwrap()[0]));
        (value, keys.is_whole())
    }
}

/// Each of `sequences` ends with its last value, read whole. The carry of its last cut is that of a writer that never
/// stopped: the same items by the same index entries, under the same head rows.
fn check(per: PieceTapes, sequences: &[&str]) {
    let mut wrong = vec![];
    for s in sequences {
        let tape = s.chars().fold(Tape::new(per), Tape::act);
        let newest = tape.newest();
        let last = (s.chars()).rfind(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if newest != (last, true) {
            wrong.push(format!("{per:?} {s}: {newest:?}"));
        }
        let straight = s.replace(['L', 'R'], "");
        if s.contains('C') && straight != **s {
            let never = straight.chars().fold(Tape::new(per), Tape::act);
            if tape.carry() != never.carry() {
                wrong.push(format!("{per:?} {s}: another carry than {straight}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

fn check_both(sequences: &[&str]) {
    check(PieceTapes::Each, sequences);
    check(PieceTapes::One, sequences);
}

/// The first group of puts after a cut whose piece doesn't carry its keys: a resume after a close takes it over the
/// keys of the piece before, as any later put.
#[test]
fn the_first_group_after_a_cut_outlives_a_close() {
    check_both(&["aLCbRC.", "aLbCcRC.", "aCLRbRC."]);
}

/// A keyed track first written after a close, before a crash: the cut after the resume carries its keys.
#[test]
fn a_track_new_since_a_close_is_carried_after_a_crash() {
    check_both(&["aLCb", "aLbCc", "aLCbC."]);
}

/// A crash right after a cut, then a close without a put: the piece has its keys all the same.
#[test]
fn a_piece_closed_after_a_crash_in_its_carry_has_its_keys() {
    check_both(&["aCLRb", "aCLR.", "aCLLR."]);
}

/// Every order of `acts` up to `len` long between a first put and a last one. `P` stands for a group with the next
/// letter, `K` for the next digit put alone.
fn every(per: PieceTapes, acts: &str, len: u32) {
    let acts: Vec<char> = acts.chars().collect();
    let mut all = vec![];
    for len in 0..=len {
        for n in 0..acts.len().pow(len) {
            for end in ["z", "."] {
                let (mut letters, mut digits) = ('b'.., '0'..='9');
                let mut s = String::from("a");
                for k in 0..len {
                    s.push(match acts[n / acts.len().pow(k) % acts.len()] {
                        'P' => letters.next().unwrap(),
                        'K' => digits.next().unwrap(),
                        c => c,
                    });
                }
                all.push(s + end);
            }
        }
    }
    check(per, &all.iter().map(String::as_str).collect::<Vec<_>>());
}

/// How many acts lie between the first put and the last: `STATE_CUTS_LEN=7` makes a longer run.
fn len(default: u32) -> u32 {
    std::env::var("STATE_CUTS_LEN").map_or(default, |n| n.parse().expect("a number"))
}

#[test]
fn every_short_sequence_of_groups_reads_its_newest_value() {
    every(PieceTapes::Each, "PCLR", len(5));
}

#[test]
fn every_short_sequence_of_groups_in_one_tape_reads_its_newest_value() {
    every(PieceTapes::One, "PCLR", len(5));
}

#[test]
fn every_short_sequence_with_removals_reads_its_newest_value() {
    every(PieceTapes::Each, "PKCLRX", len(4));
}

#[test]
fn every_short_sequence_with_removals_in_one_tape_reads_its_newest_value() {
    every(PieceTapes::One, "PKCLRX", len(4));
}

/// A tape 0.35.0 left with a piece that doesn't carry its keys and holds the newer value in its first group.
#[test]
fn a_stored_piece_without_its_keys_keeps_its_newer_value() {
    for s in ["RC.", "LC.", "C.", "RRC.", "R."] {
        let tape = s.chars().fold(Tape::stored(&["unmarked.wwt"]), Tape::act);
        assert_eq!(tape.newest().0, Some('b'), "{s}");
        assert_eq!(tape.newest().1, s != "R.", "{s}");
    }
}

/// A tape 0.35.0 left with the older value carried as whole: the next cut carries the newer one, which the piece
/// before still holds.
#[test]
fn a_stale_carry_is_mended_by_the_next_cut() {
    for name in ["unclosed.wwt", "closed.wwt", "cut-again.wwt"] {
        for s in ["C.", "RC.", ".RC.", "CC.", "LCRC."] {
            let tape = Tape::stored(&[name]);
            assert_eq!(tape.newest(), (Some('a'), true), "{name}");
            let tape = s.chars().fold(tape, Tape::act);
            assert_eq!(tape.newest(), (Some('b'), true), "{name} {s}");
        }
        let tape = "cC.".chars().fold(Tape::stored(&[name]), Tape::act);
        assert_eq!(tape.newest(), (Some('c'), true), "{name}");
    }
}

/// The pieces before removed: the piece that stays outlives a crash with its keys.
#[test]
fn a_piece_left_alone_keeps_its_keys_through_a_crash() {
    check_both(&["aCXL.", "aCLXL.", "aCXLR.", "aCLXR.", "aCRXL."]);
}

/// A piece 0.35.0 closed without its carry: with nothing after the close, one put, two, and closed again. The last
/// lies in a tape per piece.
const NO_CARRY: [&[&str]; 5] = [
    &["no-carry.wwt"],
    &["no-carry-put.wwt"],
    &["no-carry-puts.wwt"],
    &["no-carry-again.wwt"],
    &["no-carry-0.wwt", "no-carry-1.wwt", "no-carry-2.wwt"],
];

/// A piece 0.35.0 closed without its carry: the pieces before it hold the only copy of its keys, so a removal of them
/// first cuts to a piece that carries the keys.
#[test]
fn a_stored_piece_without_its_carry_keeps_its_keys_through_a_removal() {
    for (names, value) in NO_CARRY.into_iter().zip(['a', 'a', 'a', 'a', 'b']) {
        assert_eq!(Tape::stored(names).newest(), (None, false), "{names:?}");
        for s in [
            "X", "X.", "XL.", "XR.", ".X.", ".RX", ".LX.", "RXL", "LXLXR.", "XX", "XC.", "CX.",
        ] {
            let tape = s.chars().fold(Tape::stored(names), Tape::act);
            assert_eq!(tape.newest(), (Some(value), true), "{names:?} {s}");
        }
        let tape = "XcLR.".chars().fold(Tape::stored(names), Tape::act);
        assert_eq!(tape.newest(), (Some('c'), true), "{names:?}");
    }
}

/// The piece before alone removed, an older one kept: its value isn't lost, nor the older one taken for it.
#[test]
fn a_removal_in_the_middle_keeps_the_keys_in_force() {
    for s in ["H", "H.", "HL.", "HR.", ".HR.", "RHLXL."] {
        let tape = s.chars().fold(Tape::stored(NO_CARRY[4]), Tape::act);
        assert_eq!(tape.newest(), (Some('b'), true), "{s}");
    }
    check(
        PieceTapes::Each,
        &["aCbCH.", "aCbCHL.", "aCbCLHL.", "aCbCLHR.", "aCbCLRHL."],
    );
}

/// A piece that carries its keys is never cut by a removal.
#[test]
fn a_removal_cuts_no_piece_that_has_its_carry() {
    for per in [PieceTapes::Each, PieceTapes::One] {
        for s in ["aCX", "aCLX", "aCLRX", "aCRX", "aCbRX", "aCbLRX"] {
            let tape = s.chars().fold(Tape::new(per), Tape::act);
            assert_eq!(tape.chain.seq(), 1, "{per:?} {s}");
        }
    }
}

/// The definitions of the piece before don't read, so its keys can't be carried: the removal is refused and takes
/// nothing. A cut with the application's definitions starts a piece whose older ones may go.
#[test]
fn a_removal_that_would_lose_the_only_keys_is_refused() {
    let mut tape = Tape::stored_with(NO_CARRY[4], |piece, bytes| {
        let name = b"parts";
        let at: Vec<usize> = (0..bytes.len() - name.len())
            .filter(|i| piece == 1 && bytes[*i..].starts_with(name))
            .collect();
        assert_eq!(at.is_empty(), piece != 1);
        for i in at {
            bytes[i] ^= 0xff;
        }
    });
    for _ in 0..2 {
        let refused = tape.chain.remove(&[0, 1]).unwrap_err();
        let why = RemovedRefusal::OnlyCopy {
            seq: 2,
            track: tape.keyed,
        };
        assert!(
            matches!(&refused, WriteError::Input(InputError::Removed(w)) if *w == why),
            "{refused:?}"
        );
        assert_eq!((tape.chain.seq(), tape.chain.closed().len()), (2, 2));
    }
    let tape = "Cc".chars().fold(tape, Tape::act);
    let tape = "XLR.".chars().fold(tape, Tape::act);
    assert_eq!(tape.newest().0, Some('c'));
}

/// A piece after another whose head doesn't read, looked at alone: nothing says that it carries its keys.
#[test]
fn a_piece_whose_head_is_lost_never_calls_its_keys_whole() {
    let tape = "aCbR".chars().fold(Tape::new(PieceTapes::Each), Tape::act);
    let mut bytes = crate::order_clock::tapes(&tape.mem).pop().unwrap();
    let keys = |bytes: &[u8]| {
        let r = TapeReader::open(bytes).unwrap();
        let read = r.head(0).unwrap().head.is_some();
        let keys = r.keys_at(0, tape.keyed, b"", u64::MAX).unwrap();
        (read, keys.items.len(), keys.is_whole())
    };
    assert_eq!(keys(&bytes), (true, 1, true));
    bytes[100] ^= 0xff;
    assert_eq!(keys(&bytes), (false, 1, false));
}
