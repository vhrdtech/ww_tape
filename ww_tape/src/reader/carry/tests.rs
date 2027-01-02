//! One walk of a carry against a walk of its own per row: the same answers on whole, torn, damaged and headless pieces,
//! and the blocks read for thousands of rows.

use std::cell::Cell;

use shrink_wrap::prelude::*;

use super::super::state::tests::states_one_by_one;
use super::*;
use crate::piece::TrackStart;
use crate::state::Slot;
use crate::{
    ChainOptions, ClockOrigin, ClockSpec, Definitions, EventsDef, FLAG_GROUP, FLAG_WITH_NEXT,
    FullVersion, Items, Magnitude, MemPieces, MemSink, OwnerId, PieceChain, PieceTapes, Segment,
    StatePolicy, SyncPolicy, TapeWriter, TrackKind, TrackNum, TrackRepeat, TrackSpec, Version,
    WriterOptions, clock_key, track_key,
};

/// Bytes that count the reads made of them.
struct Counted<'a> {
    bytes: &'a [u8],
    reads: Cell<u64>,
}

impl ByteSource for Counted<'_> {
    type Error = super::super::OutOfRange;

    fn size(&self) -> Result<u64, Self::Error> {
        self.bytes.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.reads.set(self.reads.get() + 1);
        self.bytes.read_at(offset, buf)
    }
}

/// `n` state tracks on one clock, every third one keyed, and their numbers.
fn tracks(n: u32) -> (Definitions, Vec<(TrackNum, bool)>) {
    let mut defs = Definitions::new();
    let clock = defs
        .define_clock(ClockSpec {
            key: clock_key(0xca, &[], 1),
            rate: Magnitude::pow10(9).into(),
            resolution: Magnitude::pow10(-9).into(),
            origin: ClockOrigin::Boot,
            label: "test",
            owner: [0; 32],
        })
        .unwrap();
    let numbers = (0..n)
        .map(|k| {
            let keyed = k % 3 == 0;
            let track = TrackSpec {
                key: track_key(0xca, &[Segment::Index(k)]),
                clock,
                dimensions: RefVec::Slice { slice: &[] },
                items: Items::WireWeaver {
                    api: FullVersion::new("carry_api", Version::new(0, 1, 0)),
                    bundle: RefVec::Slice { slice: &[] },
                    path: RefVec::Slice {
                        slice: &[UNib32(1)],
                    },
                    keys: RefVec::Slice { slice: &[] },
                    item: None,
                    wire: Some(crate::WireVersion::new(1, 0)),
                },
                label: "a track of many",
                repeat: if keyed {
                    TrackRepeat::KEYED
                } else {
                    TrackRepeat::State(StatePolicy::DEFAULT)
                },
                kind: TrackKind::Events(EventsDef::INSTANTS),
                relations: RefVec::Slice { slice: &[] },
                owner: [0; 32],
                defined_twice: false,
            };
            (defs.define_track(track).unwrap(), keyed)
        })
        .collect();
    (defs, numbers)
}

/// A chain of two pieces in one tape: an item on each of `n` tracks, a cut, and an item on each of the first 20 in the
/// second piece, which is closed or left open. The tape and the numbers of its tracks.
fn tape(n: u32, closed: bool) -> (Vec<u8>, Vec<(TrackNum, bool)>) {
    let (defs, tracks) = tracks(n);
    let mem = MemPieces::new();
    let options = ChainOptions {
        tapes: PieceTapes::One,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            ..Default::default()
        },
        ..Default::default()
    };
    let owner = OwnerId([0xca; 32]);
    let mut chain = PieceChain::create_on(mem.clone(), owner, 0, &[], options).unwrap();
    let put = |chain: &mut PieceChain<MemPieces>, ticks, (track, keyed)| {
        let item = i64::to_le_bytes(ticks);
        let put = if keyed {
            chain.put_key(&defs, track, ticks, b"/key", &item)
        } else {
            chain.put(&defs, track, ticks, &item)
        };
        assert!(put.unwrap());
    };
    for (ticks, track) in (0..).zip(&tracks) {
        put(&mut chain, ticks, *track);
    }
    chain.cut_now(&defs).unwrap();
    for (ticks, track) in (100_000..).zip(tracks.iter().take(20)) {
        put(&mut chain, ticks, *track);
    }
    if closed {
        chain.close().unwrap();
    } else {
        drop(chain);
    }
    (mem.get(&0).unwrap().unwrap().to_vec().unwrap(), tracks)
}

/// Whether the block at `offset` of piece `i` lies in its carry, by a walk of its own from the piece's start.
fn in_carry<S: ByteSource>(r: &TapeReader<S>, i: usize, offset: u64) -> bool {
    let p = &r.pieces()[i];
    let mut at = p.start;
    while at <= p.start.saturating_add(offset) && at < p.end {
        let Ok(Ok((b, end))) = r.good_block(at, p.end) else {
            return true;
        };
        let b = b.block();
        if at == p.start {
            if b.kind != BlockKind::PieceHead {
                return false;
            }
        } else if !b.kind.holds_records()
            || b.flags & (FLAG_WITH_NEXT | FLAG_GROUP) != FLAG_WITH_NEXT
        {
            break;
        }
        at = end;
    }
    offset < at - p.start
}

/// Where the blocks of piece `i` start and the last ends, as offsets in the piece, up to one that doesn't read.
fn boundaries<S: ByteSource>(r: &TapeReader<S>, i: usize) -> Vec<u64> {
    let p = &r.pieces()[i];
    let mut out = vec![0];
    let mut at = p.start;
    while at < p.end
        && let Ok(Ok((_, end))) = r.good_block(at, p.end)
    {
        out.push(end - p.start);
        at = end;
    }
    out
}

/// The blocks of piece 1's carry, by where they start and end in the tape.
fn carry_blocks(tape: &[u8]) -> Vec<(usize, usize)> {
    let r = TapeReader::open(tape).unwrap();
    let start = r.pieces()[1].start;
    let ends = boundaries(&r, 1);
    ends.windows(2)
        .skip(1)
        .take_while(|w| in_carry(&r, 1, w[0]))
        .map(|w| ((start + w[0]) as usize, (start + w[1]) as usize))
        .collect()
}

/// Every answer about the carry of each piece of `tape` against walks of their own; how many rows of the last piece
/// were said carried, and how many not.
fn check(tape: &[u8], tracks: &[(TrackNum, bool)], case: &str) -> (usize, usize) {
    let r = TapeReader::open(tape).unwrap();
    let mut last = (0, 0);
    for i in 0..r.pieces().len() {
        // one walk asked in any order, and at places no block starts at
        let mut asked: Vec<u64> = boundaries(&r, i);
        asked.extend(asked.clone().iter().map(|at| at + 1));
        asked.extend([u64::MAX - 1, 0]);
        let expected: Vec<bool> = asked.iter().map(|at| in_carry(&r, i, *at)).collect();
        let (mut ahead, mut back) = (r.carry(i).unwrap(), r.carry(i).unwrap());
        for (at, held) in asked.iter().zip(&expected) {
            assert_eq!(ahead.holds(*at).unwrap(), *held, "{case}: {i} at {at}");
        }
        for (at, held) in asked.iter().zip(&expected).rev() {
            assert_eq!(back.holds(*at).unwrap(), *held, "{case}: {i} at {at}");
        }

        let entries = r.state_entries(i).unwrap();
        let carried = |number: TrackNum| {
            let mut of = entries
                .iter()
                .filter(|(_, s)| s.slot == Slot::Track { number });
            of.next().is_some_and(|(e, _)| in_carry(&r, i, e.offset))
        };
        let head = r.head(i).unwrap().head.as_ref();
        let after = head.is_some_and(|(h, _)| h.prev.is_some());
        let rows: &[TrackStart] = head.map_or(&[], |(_, rows)| rows);
        let lacking: Vec<TrackNum> = rows
            .iter()
            .filter(|t| after && !t.not_carried && !carried(t.track_number))
            .map(|t| t.track_number)
            .collect();
        assert_eq!(r.tracks_not_carried(i).unwrap(), lacking, "{case}: {i}");

        for offset in [0, boundaries(&r, i).len() as u64 * 1000, u64::MAX] {
            let defs = r.definitions_at(i, offset).unwrap();
            let named: Vec<TrackNum> = defs.not_carried.iter().map(|t| t.track_number).collect();
            let expected: Vec<TrackNum> = lacking
                .iter()
                .filter(|number| !defs.items.contains_key(&Slot::Track { number: **number }))
                .copied()
                .collect();
            assert_eq!(named, expected, "{case}: {i} at {offset}");
        }
        for (track, _) in tracks.iter().filter(|(_, keyed)| *keyed) {
            let Some(row) = rows.iter().find(|t| t.track_number == *track) else {
                continue;
            };
            let keys = r.keys_at(i, *track, b"", u64::MAX).unwrap();
            let expected = after && !(row.keys_carried && carried(*track));
            assert_eq!(keys.not_carried, expected, "{case}: {i} {track:?}");
        }
        assert_eq!(
            r.states_in(i, u64::MAX).unwrap(),
            states_one_by_one(&r, i, u64::MAX),
            "{case}: {i}"
        );
        last = (rows.len() - lacking.len(), lacking.len());
    }
    last
}

#[test]
fn a_whole_carry_is_answered_as_by_a_walk_per_row() {
    for closed in [false, true] {
        let (bytes, tracks) = tape(150, closed);
        assert!(carry_blocks(&bytes).len() > 5);
        assert_eq!(check(&bytes, &tracks, "whole"), (150, 0));
    }
}

/// A crash at each block of the carry and inside each: what the piece holds then grows by a block from one case to the
/// next, and each reader answers for the bytes it opened.
#[test]
fn a_torn_carry_is_answered_as_by_a_walk_per_row() {
    let (bytes, tracks) = tape(150, false);
    for (start, end) in carry_blocks(&bytes) {
        for at in [start, start + 40, end] {
            let (_, lacking) = check(&bytes[..at], &tracks, &format!("torn at {at}"));
            assert!(lacking > 0, "torn at {at}");
        }
    }
}

/// A damaged block in the carry of a piece whose index still lists it: a record past it counts as carried.
#[test]
fn a_damaged_carry_is_answered_as_by_a_walk_per_row() {
    for closed in [false, true] {
        let (bytes, tracks) = tape(150, closed);
        for (start, end) in carry_blocks(&bytes) {
            let mut bad = bytes.clone();
            bad[usize::midpoint(start, end)] ^= 0x10;
            check(&bad, &tracks, &format!("damaged at {start}, {closed}"));
        }
    }
}

/// A head that doesn't read, and a tape begun without one.
#[test]
fn a_piece_without_its_head_is_answered_as_by_a_walk_per_row() {
    for closed in [false, true] {
        let (mut bytes, tracks) = tape(150, closed);
        let start = TapeReader::open(&bytes[..]).unwrap().pieces()[1].start;
        bytes[start as usize + 60] ^= 0x10;
        check(&bytes, &tracks, "damaged head");
    }
    let (defs, tracks) = tracks(6);
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let bytes = w.sink().tape();
    for (track, keyed) in &tracks {
        if *keyed {
            w.put_key(&defs, *track, 1, b"/key", b"item").unwrap();
        } else {
            w.put(&defs, *track, 1, b"item").unwrap();
        }
    }
    let bytes = bytes.to_vec().unwrap();
    assert_eq!(check(&bytes, &tracks, "headless"), (0, 0));
}

/// 5,000 rows read the carry's blocks once per question, not once per row: each block takes two reads, its header and
/// its bytes, and the piece's index a few more.
#[test]
fn many_rows_read_the_carry_once() {
    const ROWS: u32 = 5000;
    const INDEX_READS_MAX: u64 = 64;
    let (bytes, tracks) = tape(ROWS, true);
    let blocks = carry_blocks(&bytes).len() as u64;
    assert!(blocks > 100, "{blocks} blocks");
    let src = Counted {
        bytes: &bytes,
        reads: Cell::new(0),
    };
    let r = TapeReader::open(&src).unwrap();
    let (_, rows) = r.head(1).unwrap().head.as_ref().unwrap();
    assert_eq!(rows.len(), ROWS as usize);
    let head_end = boundaries(&r, 1)[1];
    let max = 2 * blocks + INDEX_READS_MAX;
    let reads = |what: &str, ask: &dyn Fn()| {
        let before = src.reads.get();
        ask();
        let n = src.reads.get() - before;
        assert!(n <= max, "{what}: {n} reads for {blocks} blocks");
    };
    reads("the tracks not carried", &|| {
        assert_eq!(r.tracks_not_carried(1).unwrap(), []);
    });
    reads("the definitions after the head", &|| {
        let defs = r.definitions_at(1, head_end).unwrap();
        assert!(defs.items.is_empty() && defs.not_carried.is_empty());
    });
    reads("the states of every track", &|| {
        let plain = tracks.iter().filter(|(_, keyed)| !keyed).count();
        assert_eq!(r.states_in(1, u64::MAX).unwrap().len(), plain);
    });
}
