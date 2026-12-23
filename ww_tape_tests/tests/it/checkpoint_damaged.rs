//! An unclosed piece with a damaged older index block: the reader goes from its newest checkpoint, scans what lies
//! before the break, and names every stretch it could not read (FMT-4).

use ww_tape::index::IndexBlock;
use ww_tape::reader::Found;
use ww_tape::{
    Block, BlockKind, Layout, MemSink, PieceInfo, SD_RESUME_ALIGN, SyncPolicy, TapeReader,
    TapeWriter,
};

use crate::keyed_carry::boundaries;
use crate::reclose::write;

/// A block of the piece: where it starts and ends, and its kind.
type Placed = (usize, usize, BlockKind);

/// An unclosed piece of `layout` with several checkpoints, its last block one, and its blocks.
fn written(layout: Layout) -> (Vec<u8>, Vec<Placed>) {
    let o = crate::resume::options(0);
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    w.set_layout(layout).unwrap();
    w.set_producer(&o.producer);
    w.set_index_policy(o.index).unwrap();
    w.set_near_policy(o.near);
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    let tape = w.sink().tape();
    write(&mut w, 0..60);
    let bytes = tape.to_vec().unwrap();
    let ends = boundaries(&bytes);
    let blocks: Vec<Placed> = ends
        .windows(2)
        .map(|w| (w[0], w[1], Block::read(&bytes[w[0]..w[1]]).unwrap().kind))
        .collect();
    let last = blocks
        .iter()
        .rposition(|b| b.2 == BlockKind::Index)
        .unwrap();
    let end = blocks[last].1;
    (bytes[..end].to_vec(), blocks[..=last].to_vec())
}

/// The layouts read: one whose reader stops at damage, one whose reader goes on past it.
fn layouts() -> [Layout; 2] {
    [Layout::UNALIGNED, Layout::UNALIGNED.on_sd_card()]
}

/// The index blocks among `blocks`.
fn indexes(blocks: &[Placed]) -> Vec<Placed> {
    blocks
        .iter()
        .filter(|b| b.2 == BlockKind::Index)
        .copied()
        .collect()
}

/// `bytes` with a byte of the body of each of `blocks` flipped.
fn flipped(bytes: &[u8], blocks: &[Placed]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for b in blocks {
        out[b.0 + 40] ^= 0x55;
    }
    out
}

/// The offsets of the blocks an open of `bytes` lists, each once, and the piece found by its newest checkpoint.
fn listed(bytes: &[u8]) -> (Vec<usize>, PieceInfo) {
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1);
    let p = r.pieces()[0].clone();
    assert!(matches!(p.found, Found::Checkpoint { .. }), "{:?}", p.found);
    let entries = r.entries(0).unwrap();
    for w in entries.windows(2) {
        assert!(w[0] != w[1], "listed twice: {:?}", w[0]);
    }
    let mut at: Vec<usize> = entries.iter().map(|e| e.offset as usize).collect();
    at.dedup();
    (at, p)
}

/// Whether a gap of `p` holds `block` whole.
fn told(p: &PieceInfo, block: &Placed) -> bool {
    p.gaps
        .iter()
        .any(|(at, len)| *at as usize <= block.0 && block.1 <= (*at + *len) as usize)
}

/// Every block of the piece is listed once or lies in a stretch the reader names, wherever the index chain breaks
/// and whichever block before the break is damaged with it.
#[test]
fn every_block_is_listed_or_told_lost() {
    for layout in layouts() {
        let (bytes, blocks) = written(layout);
        let ix = indexes(&blocks);
        assert!(ix.len() >= 4, "checkpoints: {}", ix.len());
        for broken in &ix[..ix.len() - 1] {
            for other in blocks.iter().filter(|b| b.0 <= broken.0) {
                let mut hit = vec![*broken];
                if other.0 != broken.0 {
                    hit.push(*other);
                }
                let (at, p) = listed(&flipped(&bytes, &hit));
                for b in &blocks {
                    let unlisted_kind = matches!(b.2, BlockKind::Index | BlockKind::PieceHead);
                    let lost = !at.contains(&b.0) && (!unlisted_kind || hit.contains(b));
                    assert!(
                        !lost || told(&p, b),
                        "{layout:?}: {hit:?} damaged, {b:?} neither listed nor in {:?}",
                        p.gaps
                    );
                }
                assert_eq!(p.cut, None, "the blocks after the damage are read");
                assert_eq!(p.end, bytes.len() as u64);
            }
        }
    }
}

/// A lookup of a record before the break says it is not whole when a block may hide in the stretch not read.
#[test]
fn a_lookup_past_the_break_is_not_whole() {
    for layout in layouts() {
        let (bytes, blocks) = written(layout);
        let whole = TapeReader::open(&bytes[..]).unwrap();
        let slot = ww_tape::Slot::Producer;
        assert!(whole.state_at(0, slot, u64::MAX).unwrap().is_whole());
        let ix = indexes(&blocks);
        let last = ix[ix.len() - 2];
        let bad = flipped(&bytes, &ix[..ix.len() - 1]);
        let r = TapeReader::open(&bad[..]).unwrap();
        let got = r.state_at(0, slot, last.0 as u64 + 1).unwrap();
        assert!(!got.is_whole(), "{layout:?}: {got:?}");
    }
}

/// An index block damaged alone costs no block of data on a layout with gaps, and no more than the stretch from the
/// first damaged one to the first block listed without them.
#[test]
fn a_gap_layout_reads_past_the_damaged_index() {
    let (bytes, blocks) = written(Layout::UNALIGNED.on_sd_card());
    assert_eq!(SD_RESUME_ALIGN, 512);
    let ix = indexes(&blocks);
    let bad = flipped(&bytes, &ix[1..2]);
    let (at, p) = listed(&bad);
    let b = Block::read(&bytes[ix[2].0..ix[2].1]).unwrap();
    let first = IndexBlock::read(&b).unwrap().entries().next().unwrap();
    assert_eq!(first.offset as usize, ix[1].1);
    assert_eq!(at, listed(&bytes).0);
    assert_eq!(p.gaps, [(ix[1].0 as u64, (ix[1].1 - ix[1].0) as u64)]);
}

/// A piece written on after a close whose final index is damaged, the checkpoint after it whole: a resume keeps that
/// close, on either layout, and the close it writes hashes on from it.
#[test]
fn a_resume_past_a_damaged_final_index_keeps_its_close() {
    use ww_tape::{TapeSink, WriterOptions};
    for layout in layouts() {
        let options = WriterOptions {
            layout,
            ..crate::resume::options(0)
        };
        let resume = |bytes: &[u8]| {
            let mut sink = MemSink::new();
            sink.write_all(bytes).unwrap();
            TapeWriter::resume_on(sink, options.clone()).unwrap()
        };
        let mut bytes = written(layout).0;
        for round in 1..3 {
            let (mut w, _) = resume(&bytes);
            write(&mut w, round * 100..round * 100 + 20);
            bytes = crate::reclose::close(w);
        }
        let closes = crate::reclose::closes(&bytes);
        let last = closes[1].1.final_index.unwrap() as usize;
        let (mut w, _) = resume(&bytes);
        let tape = w.sink().tape();
        write(&mut w, 300..340);
        let mut torn = tape.to_vec().unwrap();
        torn[last + 40] ^= 0x55;
        let (mut w, resumed) = resume(&torn);
        assert_eq!(resumed.kept_bytes, torn.len() as u64, "{layout:?}");
        write(&mut w, 400..410);
        let done = crate::reclose::close(w);
        let after = crate::reclose::closes(&done);
        assert_eq!(after.len(), 3, "{layout:?}");
        assert_eq!(after[1].1.hash, closes[1].1.hash);
        assert_eq!(after[2].1.prev, Some(closes[1].0));
    }
}
