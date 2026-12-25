//! Clocks of several owners in one chain (TRACK-7): one key is a clock per owner, with a number and maps of its own,
//! also after a close, a resume and a cut, and however many owners a cut carries.

use std::collections::BTreeMap;

use crate::definitions::{CLOCK, clock, track};
use shrink_wrap::prelude::*;
use ww_tape::{
    BlockKind, BlockWriter, ChainOptions, ClockNum, ClockSpec, ClockTime, CutPolicy, Definitions,
    Describe, MapSegment, MemPieces, OwnerId, PieceChain, PieceTapes, Ratio64, SyncPolicy,
    TapeReader, TrackNum, TrackSpec, WriterOptions,
};

const CHAIN: OwnerId = OwnerId([0x6f; 32]);

/// Owner `n`, from 1.
fn owner(n: u32) -> [u8; 32] {
    let mut o = [0x0e; 32];
    o[..4].copy_from_slice(&n.to_le_bytes());
    o
}

/// The clock of key `key` as `owner` defines it, labelled `label`.
fn clock_of(key: u32, owner: [u8; 32], label: &'static str) -> ClockSpec<'static> {
    let Describe::Clock(c) = clock(key) else {
        unreachable!("clock() gives a clock")
    };
    ClockSpec {
        owner,
        label,
        ..c.spec()
    }
}

/// Track 20's key as `owner` has it, on `clock`.
fn track_of(clock: ClockNum, owner: [u8; 32]) -> TrackSpec<'static> {
    let Describe::Track(t) = track(20, CLOCK) else {
        unreachable!("track() gives a track")
    };
    TrackSpec {
        clock,
        owner,
        ..t.spec()
    }
}

/// What an owner has in the tape: its clock, the clock it maps to, and its track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Own {
    from: ClockNum,
    to: ClockNum,
    track: TrackNum,
}

/// Owner `n`'s clocks of keys 1 and 2, its map of tick 0 to tick `1000 * n`, and its track on the first.
fn define(defs: &mut Definitions, n: u32) -> Own {
    let from = defs.define_clock(clock_of(1, owner(n), "device")).unwrap();
    let to = defs.define_clock(clock_of(2, owner(n), "host")).unwrap();
    let segments =
        [MapSegment::new(0, None, i64::from(n) * 1000, Ratio64::new(1, 1).unwrap(), 0).unwrap()];
    defs.define_all(&[Describe::Map(ww_tape::ClockMap {
        from,
        to,
        segments: RefVec::Slice { slice: &segments },
    })])
    .unwrap();
    let track = defs.define_track(track_of(from, owner(n))).unwrap();
    Own { from, to, track }
}

/// One record of `own`'s track.
fn write(c: &mut PieceChain<MemPieces>, defs: &Definitions, own: Own, ticks: i64) {
    let mut buf = vec![0u8; 256];
    let id = c.writer().unwrap().next_id();
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id, &[own.from]).unwrap();
    b.push(own.track, ClockTime::new(own.from, ticks), &[b"x"])
        .unwrap();
    let len = b.finish();
    c.write_block(defs, &buf[..len]).unwrap();
}

fn options() -> ChainOptions {
    ChainOptions {
        tapes: PieceTapes::Each,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            ..Default::default()
        },
        cut: CutPolicy::default(),
    }
}

/// Piece `key` of `mem` alone says what each of `owners` defined: its clocks, its map and its track on its clock.
fn holds(mem: &MemPieces, key: u64, owners: &BTreeMap<u32, Own>) {
    let bytes = mem.get(&key).unwrap().unwrap().to_vec().unwrap();
    let r = TapeReader::open(&bytes[..]).unwrap();
    let at = r.definitions_at(0, u64::MAX).unwrap();
    assert!(at.is_whole(), "piece {key}: {:?}", at.lost);
    assert!(at.not_carried.is_empty(), "piece {key}: tracks left out");
    let (mut clocks, mut maps, mut tracks) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for item in at.items() {
        match Describe::from_ww_bytes(&item).unwrap() {
            Describe::Clock(c) => {
                clocks.insert((c.key, c.owner), c.number);
            }
            Describe::Map(m) => {
                let b0 = m.segments.iter().next().unwrap().unwrap().b0;
                maps.insert((m.from, m.to), b0);
            }
            Describe::Track(t) => {
                tracks.insert(t.owner, (t.number, t.clock));
            }
            _ => {}
        }
    }
    assert_eq!(clocks.len(), 2 * owners.len(), "piece {key}");
    for (n, own) in owners {
        let key_of = |k| clock_of(k, owner(*n), "").key;
        assert_eq!(clocks[&(key_of(1), owner(*n))], own.from, "owner {n}");
        assert_eq!(clocks[&(key_of(2), owner(*n))], own.to, "owner {n}");
        assert_eq!(maps[&(own.from, own.to)], i64::from(*n) * 1000, "owner {n}");
        assert_eq!(tracks[&owner(*n)], (own.track, own.from), "owner {n}");
    }
}

/// Two owners with one clock key have a clock each and a map each. Defining either again gives its number back, also
/// after its close, and a clock without an owner is a third one.
#[test]
fn one_key_of_two_owners_is_two_clocks() {
    let mut defs = Definitions::new();
    let (a, b) = (define(&mut defs, 1), define(&mut defs, 2));
    let all = [a.from, a.to, b.from, b.to];
    let distinct: std::collections::BTreeSet<_> = all.iter().collect();
    assert_eq!(distinct.len(), 4, "{all:?}");
    assert_eq!(define(&mut defs, 1), a);
    let shared = defs.define_clock(clock_of(1, [0; 32], "shared")).unwrap();
    assert!(!all.contains(&shared));
    assert!(defs.close(a.track));
    assert_eq!(define(&mut defs, 2), b, "the other owner keeps its numbers");
    assert_eq!(
        define(&mut defs, 1),
        a,
        "a closed owner gets its numbers back"
    );
    let key = clock_of(1, [0; 32], "").key;
    assert_eq!(defs.numbers().clock(key, owner(1)), Some(a.from));
    assert_eq!(defs.numbers().clock(key, owner(2)), Some(b.from));
    assert_eq!(defs.numbers().clock(key, [0; 32]), Some(shared));
    assert_eq!(defs.numbers().clock(key, owner(3)), None);
}

/// The clocks of two owners through a cut, a close and a crash: each piece holds both owners' clocks, maps and tracks,
/// and each resume gives every number back, whatever order they are defined in again.
#[test]
fn two_owners_keep_their_clocks_through_cuts_and_resumes() {
    for closed in [true, false] {
        let mem = MemPieces::new();
        let mut c = PieceChain::create_on(mem.clone(), CHAIN, 0, &[], options()).unwrap();
        let mut defs = Definitions::new();
        let owners: BTreeMap<u32, Own> = [1, 2].map(|n| (n, define(&mut defs, n))).into();
        for own in owners.values() {
            write(&mut c, &defs, *own, 5);
        }
        c.cut_now(&defs).unwrap();
        write(&mut c, &defs, owners[&1], 6);
        if closed {
            c.close().unwrap();
        } else {
            drop(c);
        }
        holds(&mem, 0, &owners);
        holds(&mem, 1, &owners);

        let (mut c, resumed) = PieceChain::resume_on(mem.clone(), CHAIN, 0, options()).unwrap();
        let mut defs = Definitions::with_numbers(resumed.numbers);
        for n in [2, 1] {
            assert_eq!(define(&mut defs, n), owners[&n], "closed: {closed}");
        }
        let third = define(&mut defs, 3);
        write(&mut c, &defs, third, 7);
        c.cut_now(&defs).unwrap();
        write(&mut c, &defs, owners[&2], 8);
        c.close().unwrap();
        let mut three = owners.clone();
        three.insert(3, third);
        holds(&mem, 2, &three);
    }
}

/// More owners than a run has blocks: a cut that gave each owner's clocks a block of their own would pass the run
/// ([ww_tape::RUN_BLOCKS_MAX]), so they share blocks and none is left out.
#[test]
fn a_cut_carries_the_clocks_of_more_owners_than_a_run_has_blocks() {
    let n = u32::try_from(ww_tape::RUN_BLOCKS_MAX).unwrap() + 900;
    let mem = MemPieces::new();
    let mut c = PieceChain::create_on(mem.clone(), CHAIN, 0, &[], options()).unwrap();
    let mut defs = Definitions::new();
    let owners: BTreeMap<u32, Own> = (1..=n).map(|k| (k, define(&mut defs, k))).collect();
    for own in owners.values() {
        write(&mut c, &defs, *own, 5);
    }
    assert_eq!(c.seq(), 0);
    c.cut_now(&defs).unwrap();
    write(&mut c, &defs, owners[&1], 6);
    c.close().unwrap();
    holds(&mem, 1, &owners);
}
