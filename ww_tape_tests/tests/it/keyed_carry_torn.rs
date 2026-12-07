//! A crash in a cut's carry on a tape of several pieces, after the piece head: a carry torn or never written reads as
//! not whole, and a resume carries the keys again from the piece before (TRACK-8).

use ww_tape::{
    Block, ChainOptions, FLAG_WITH_NEXT, MemPieces, PieceChain, PieceTapes, TapeReader, TapeSink,
};

use crate::keyed::{KEYED, PLAIN, defs};
use crate::keyed_carry::{Model, OWNER, apply, boundaries, fill, key, wide_options};

/// [wide_options] with every piece in one tape.
fn one() -> ChainOptions {
    ChainOptions {
        tapes: PieceTapes::One,
        ..wide_options()
    }
}

/// A chain in one tape: a state of [PLAIN] and the keys of [fill], a cut, one put after it. The tape's bytes and the
/// model of the keys.
fn torn_source() -> (Vec<u8>, Model) {
    let mem = MemPieces::new();
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], one()).unwrap();
    let mut model = Model::new();
    chain.put(&defs(), PLAIN, 1, b"idle").unwrap();
    fill(&mut chain, &mut model);
    chain.cut_now(&defs()).unwrap();
    apply(&mut chain, &mut model, 5000, b"/q", Some(b"after"));
    drop(chain);
    (mem.get(&0).unwrap().unwrap().to_vec().unwrap(), model)
}

/// The places in [torn_source]'s tape a crash cuts it at: right after the second piece's head, before its carry
/// (never written), and after each block of the carry and inside each (torn). The carry is the run of blocks after
/// the head marked [FLAG_WITH_NEXT].
fn tears(tape: &[u8]) -> Vec<usize> {
    let r = TapeReader::open(tape).unwrap();
    let start = usize::try_from(r.pieces()[1].start).unwrap();
    let ends = boundaries(&tape[start..]);
    let mut out = vec![start + ends[1]];
    for pair in ends.windows(2).skip(1) {
        let b = Block::read(&tape[start + pair[0]..start + pair[1]]).unwrap();
        if b.flags & FLAG_WITH_NEXT == 0 {
            break;
        }
        out.extend([start + pair[1], start + pair[1] + 40]);
    }
    assert!(
        out.len() > 6,
        "the keys take several carried blocks: {out:?}"
    );
    out
}

/// The tape cut at `at`, in a new store.
fn torn_at(tape: &[u8], at: usize) -> MemPieces {
    let mem = MemPieces::new();
    let mut sink = mem.create_whole(&0).unwrap();
    sink.write_all(&tape[..at]).unwrap();
    drop(sink);
    mem
}

/// The live keys of [KEYED] in piece `i` of `bytes` as of its end, and whether they read whole.
fn keys_in(bytes: &[u8], i: usize) -> (Model, bool) {
    let r = TapeReader::open(bytes).unwrap();
    let k = r.keys_at(i, KEYED, b"", u64::MAX).unwrap();
    let keys = k
        .items
        .iter()
        .map(|(k, s)| (k.clone(), s.keyed().unwrap().value.unwrap().to_vec()))
        .collect();
    (keys, k.is_whole())
}

/// A crash after the head of a cut's piece, before its carry or inside it: the piece's keys read as not whole,
/// never as a set that lacks keys, and the tracks whose definitions the carry was to hold, the keyed one and the plain
/// state track, are named as not carried.
#[test]
fn a_carry_torn_or_never_written_reads_as_not_whole() {
    let (tape, _) = torn_source();
    for at in tears(&tape) {
        let r = TapeReader::open(&tape[..at]).unwrap();
        assert_eq!(r.pieces().len(), 2, "crash at {at}");
        let all = r.keys_at(1, KEYED, b"", u64::MAX).unwrap();
        assert!(all.not_carried, "crash at {at}: {} keys", all.items.len());
        assert!(!all.is_whole(), "crash at {at}");
        let one = r.key_at(1, KEYED, &key(7), u64::MAX).unwrap();
        assert!(one.not_carried && !one.is_whole(), "crash at {at}");
        let (_, rows) = r.head(1).unwrap().head.as_ref().unwrap();
        assert!(rows.iter().all(|r| !r.not_carried), "the cut had room");
        let defs = r.definitions_at(1, u64::MAX).unwrap();
        for track in [KEYED, PLAIN] {
            assert!(
                defs.not_carried.iter().any(|t| t.track_number == track),
                "crash at {at}: {track:?} not named in {:?}",
                defs.not_carried
            );
        }
    }
}

/// The carry whole: the second piece names no track as not carried and reads its keys whole.
#[test]
fn a_whole_carry_reads_whole() {
    let (tape, model) = torn_source();
    let r = TapeReader::open(&tape[..]).unwrap();
    let named = r.definitions_at(1, u64::MAX).unwrap().not_carried;
    assert_eq!(named, []);
    let (keys, whole) = keys_in(&tape, 1);
    assert!(whole);
    assert_eq!(keys, model);
}

/// The calls after a crash in a cut's carry: a resume, a close, a resume again and a cut, without a put. Every piece
/// after the crash reads its keys right or as not whole; the last one, read alone, holds them all, whole.
#[test]
fn a_resume_after_a_torn_carry_carries_the_keys_again() {
    let (tape, mut model) = torn_source();
    model.remove(&b"/q"[..]);
    for at in tears(&tape) {
        let mem = torn_at(&tape, at);
        let (chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, one()).unwrap();
        chain.close().unwrap();
        let (mut chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, one()).unwrap();
        chain.cut_now(&defs()).unwrap();
        chain.close().unwrap();
        let bytes = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
        let n = TapeReader::open(&bytes[..]).unwrap().pieces().len();
        assert_eq!(n, 3, "crash at {at}");
        for i in 1..n {
            let (keys, whole) = keys_in(&bytes, i);
            assert!(
                !whole || keys == model,
                "crash at {at}: piece {i} whole with {} keys",
                keys.len()
            );
        }
        let (keys, whole) = keys_in(&bytes, n - 1);
        assert!(whole, "crash at {at}: the last piece's keys not whole");
        assert_eq!(keys, model, "crash at {at}");
    }
}
