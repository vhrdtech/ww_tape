//! A tape carried whole in an item of another: its blocks, final index, close and tail lie verbatim in a block of
//! the carrying piece. Recovery, salvage and resume take them for the item's bytes, never for blocks of the tape
//! that carries them.

use ww_tape::index::IndexPolicy;
use ww_tape::piece::{PieceHead, PieceId, PieceIdent};
use ww_tape::reader::Found;
use ww_tape::{
    BlockKind, BlockWriter, ClockNum, ClockTime, FileBlocks, MemSink, OwnerId, SessionTag,
    TapeReader, TapeSink, TapeWriter, TrackNum,
};

use crate::reclose::write;
use crate::resume::{begin, options};

/// Bytes between the carrying piece's checkpoints after the carrying block: more than it and the blocks after it, so
/// the carried tape's final index is the newest index block in the bytes.
const QUIET_CHECKPOINT_BYTES: u64 = 1 << 20;

/// A closed tape of `n` record blocks, of owner `[owner; 32]` and its own session.
fn carried(owner: u8, n: i64) -> Vec<u8> {
    let mut w = TapeWriter::create_on(MemSink::new(), ww_tape::SyncPolicy::None);
    let o = options(0);
    w.set_layout(o.layout).unwrap();
    w.set_index_policy(o.index).unwrap();
    let owner = OwnerId([owner; 32]);
    let head = PieceHead {
        ident: PieceIdent {
            id: PieceId::first(&owner),
            owner,
            seq: 0,
        },
        prev: None,
        prev_session: SessionTag::NONE,
        integrity: ww_tape::Integrity::Full,
        unlisted_keys_unknown: false,
    };
    w.begin_piece(&head, &[]).unwrap();
    write(&mut w, 1000..1000 + n);
    let tape = w.sink().tape();
    w.close().unwrap();
    tape.to_vec().unwrap()
}

/// A records block of `w`'s next id with one record whose item is `item`.
fn carrier<S: TapeSink>(w: &TapeWriter<S>, item: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; item.len() + 256];
    let mut b = BlockWriter::new(
        &mut buf,
        BlockKind::Records,
        w.next_id(),
        &[ClockNum::new(1)],
    )
    .unwrap();
    b.push(
        TrackNum::new(9),
        ClockTime::new(ClockNum::new(1), 500),
        &[item],
    )
    .unwrap();
    let len = b.finish();
    buf.truncate(len);
    buf
}

/// Every good block of `bytes` in file order, past junk: offset, kind and length.
fn blocks(bytes: &[u8]) -> Vec<(u64, BlockKind, usize)> {
    let mut rd = FileBlocks::with_recovery(bytes, ww_tape::Recovery::Resync);
    let mut out = vec![];
    while let Some(b) = rd.next_block() {
        if let Ok(b) = b {
            let (kind, len) = (b.kind, b.bytes().len());
            out.push((rd.offset(), kind, len));
        }
    }
    out
}

/// `w`'s piece with checkpoints whose block at the returned offset carries `inner`, followed by `after` more record
/// blocks and no checkpoint; the bytes a crash leaves of it.
fn carrying(mut w: TapeWriter<MemSink>, inner: &[u8], after: i64) -> (Vec<u8>, u64) {
    write(&mut w, 0..40);
    w.set_index_policy(IndexPolicy {
        bytes: exact_units::Bytes::new(QUIET_CHECKPOINT_BYTES),
        ..options(0).index
    })
    .unwrap();
    let block = carrier(&w, inner);
    w.write_block(crate::definitions::base_defs(), &block)
        .unwrap();
    write(&mut w, 40..40 + after);
    let bytes = w.sink().tape().to_vec().unwrap();
    // a crash: the writer goes without closing
    drop(w);
    let all = blocks(&bytes);
    let at = all.iter().find(|b| b.2 == block.len()).unwrap().0;
    assert_eq!(bytes[at as usize..][..block.len()], block[..]);
    assert!(
        all.iter().any(|b| b.1 == BlockKind::Index && b.0 < at),
        "a checkpoint before the carrying block"
    );
    assert!(
        !all.iter().any(|b| b.1 == BlockKind::Index && b.0 > at),
        "none after it"
    );
    (bytes, at)
}

/// The one unclosed piece of `bytes` from `start`, found from its own newest checkpoint: every block, the carrying
/// block at `at` and the `after` blocks after it listed, the definitions kept.
fn whole_from_checkpoint(bytes: &[u8], i: usize, start: u64, at: u64, after: i64) {
    let r = TapeReader::open(bytes).unwrap();
    let found: Vec<_> = r
        .pieces()
        .iter()
        .map(|p| (p.start, p.end, p.found, p.cut))
        .collect();
    assert_eq!(
        found.len(),
        i + 1,
        "after {after}: no piece at {at}: {found:?}"
    );
    let p = &r.pieces()[i];
    assert_eq!(p.start, start, "after {after}");
    assert!(
        matches!(p.found, Found::Checkpoint { .. }),
        "after {after}: {:?}",
        p.found
    );
    assert_eq!(
        (p.end, p.cut, p.tail.is_some()),
        (r.len(), None, false),
        "after {after}: every block, unclosed"
    );
    let entries = r.entries(i).unwrap();
    assert!(
        entries
            .iter()
            .any(|e| p.start + e.offset == at && e.kind == BlockKind::Records),
        "after {after}: the carrying block is listed"
    );
    let records: std::collections::BTreeSet<u64> = entries
        .iter()
        .filter(|e| e.kind == BlockKind::Records && p.start + e.offset > at)
        .map(|e| e.offset)
        .collect();
    let written = blocks(bytes)
        .iter()
        .filter(|b| b.1 == BlockKind::Records && b.0 > at)
        .count();
    assert!(
        records.len() == written && written as i64 >= after,
        "after {after}: the blocks after it, {} of {written}",
        records.len()
    );
    let defs = r.definitions_at(i, u64::MAX).unwrap();
    assert!(
        !defs.items.is_empty() && defs.lost.is_empty() && defs.uncovered.is_empty(),
        "after {after}: the definitions kept: {defs:?}"
    );
}

/// An unclosed piece whose block carries a whole closed tape is recovered whole from its own newest checkpoint: the
/// carried tape's final index is the item's bytes, not a checkpoint of the piece. No piece appears inside the item,
/// and the piece keeps its head and definitions.
#[test]
fn a_carried_tape_is_no_piece() {
    let inner = carried(9, 30);
    assert!(TapeReader::open(&inner[..]).unwrap().pieces()[0].is_closed());
    for after in [0, 1, 20] {
        let (bytes, at) = carrying(begin(0), &inner, after);
        whole_from_checkpoint(&bytes, 0, 0, at, after);
        let r = TapeReader::open(&bytes[..]).unwrap();
        assert!(
            r.head(0).unwrap().head.is_some(),
            "after {after}: its own head"
        );
    }
}

/// A carried tape of two closed pieces: the second's start is the end of the first, found by its tail, and that
/// start lies inside the carrying block.
#[test]
fn a_carried_chain_is_no_piece() {
    let mut inner = carried(9, 30);
    inner.extend(carried(8, 20));
    assert_eq!(TapeReader::open(&inner[..]).unwrap().pieces().len(), 2);
    for after in [0, 1, 20] {
        let (bytes, at) = carrying(begin(0), &inner, after);
        whole_from_checkpoint(&bytes, 0, 0, at, after);
    }
}

/// A piece appended after junk, without a head of its own, carrying a tape: its start is the end of the junk, which
/// no good block runs across, and is recovered from its own checkpoint as before.
#[test]
fn a_carried_tape_in_an_appended_piece() {
    let inner = carried(9, 30);
    let junk = vec![0x5a_u8; 1000];
    for after in [0, 1, 20] {
        let mut sink = MemSink::new();
        sink.write_all(&junk).unwrap();
        let mut w = TapeWriter::append_on(sink, ww_tape::SyncPolicy::None).unwrap();
        w.set_layout(options(0).layout).unwrap();
        w.set_index_policy(options(0).index).unwrap();
        let (bytes, at) = carrying(w, &inner, after);
        whole_from_checkpoint(&bytes, 1, junk.len() as u64, at, after);
        let r = TapeReader::open(&bytes[..]).unwrap();
        assert!(r.head(1).unwrap().head.is_none(), "after {after}: headless");
    }
}

/// A carrying block cut off by a crash is no good block: the piece is kept up to it. A resume cuts it off, or refuses
/// where the bytes cut off hold block starts: they may be a piece written after a torn one.
#[test]
fn a_torn_carrier_keeps_the_piece_before_it() {
    let inner = carried(9, 30);
    let (bytes, at) = carrying(begin(0), &inner, 0);
    let off = bytes
        .windows(inner.len())
        .position(|w| w == &inner[..])
        .unwrap() as u64;
    let ib = blocks(&inner);
    let mut cuts = vec![at + 10, off + 10];
    for b in &ib {
        cuts.push(off + b.0 + 3);
        cuts.push(off + b.0 + b.2 as u64);
    }
    for cut in cuts {
        let torn = &bytes[..cut as usize];
        let r = TapeReader::open(torn).unwrap();
        let p = &r.pieces()[0];
        assert_eq!(
            (p.start, p.end, p.cut),
            (0, at, Some(at)),
            "cut {cut}: the piece up to the carrying block"
        );
        assert!(r.head(0).unwrap().head.is_some(), "cut {cut}");
        let defs = r.definitions_at(0, u64::MAX).unwrap();
        assert!(defs.lost.is_empty(), "cut {cut}: {defs:?}");
        let mut sink = MemSink::new();
        sink.write_all(torn).unwrap();
        if let Ok((w, _)) = TapeWriter::resume_on(sink, options(0)) {
            assert_eq!(
                w.sink().size().unwrap(),
                at,
                "cut {cut}: resumed at the carrying block"
            );
        }
    }
}
