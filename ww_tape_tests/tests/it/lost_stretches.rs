//! What no list of a piece covers after damage, and how many data blocks are missing there by the seqs around it.

use std::cell::Cell;
use std::ops::Range;

use ww_tape::piece::TAIL_LEN;
use ww_tape::{BlockKind, ByteSource, MemPieces, PieceChain, TapeReader};

use crate::keyed_carry::{blocks_of, boundaries, piece_bytes};
use crate::lost_close::{append, closed, pieces_of, resume};

/// `bytes` with those of `range` overwritten.
fn without(bytes: &[u8], range: Range<usize>) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[range].fill(0xa5);
    out
}

/// The stretches the one piece of `bytes` tells after its entries are read: where each starts and ends, and the data
/// blocks missing.
fn told(bytes: &[u8]) -> Vec<(Range<usize>, Option<u64>)> {
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1, "one piece");
    r.entries(0).unwrap();
    let place = |s: &ww_tape::LostStretch| {
        let start = usize::try_from(s.start).unwrap();
        start..start + usize::try_from(s.len).unwrap()
    };
    let lost = r.lost_stretches(0).unwrap();
    lost.iter().map(|s| (place(s), s.blocks)).collect()
}

/// The data blocks of `bytes` that start in `range`.
fn counted(bytes: &[u8], range: Range<usize>) -> u64 {
    let starts = boundaries(bytes).into_iter().filter(|b| range.contains(b));
    let data = starts.filter(|at| {
        let b = ww_tape::Block::read(&bytes[*at..]).unwrap();
        !ww_tape::index::is_structural(b.kind) && !b.is_repeat()
    });
    data.count() as u64
}

/// `mem` resumed over its damage, written on and closed.
fn gone_on(damaged: &[u8]) -> Vec<u8> {
    let mem = pieces_of(damaged);
    let mut chain: PieceChain<MemPieces> = resume(&mem).unwrap();
    append(&mut chain, 500);
    chain.close().unwrap();
    piece_bytes(&mem, 0)
}

/// A final index lost with every number of blocks before it: the piece tells how many of them held data.
#[test]
fn a_lost_index_tells_how_many_data_blocks_went_with_it() {
    for closes in [1, 2] {
        let whole = closed(closes);
        let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
        let index = *blocks_of(&whole, BlockKind::Index).last().unwrap();
        let checkpoint = blocks_of(&whole, BlockKind::Index)[0];
        let mut most = 0;
        for at in boundaries(&whole)
            .into_iter()
            .filter(|b| (checkpoint + 1..=index).contains(b))
        {
            let missing = counted(&whole, at..close);
            let told = told(&without(&whole, at..close));
            let blocks: Vec<_> = told.iter().map(|(_, n)| *n).collect();
            if at == index {
                assert_eq!(
                    blocks,
                    [],
                    "the index alone: every block it listed is found"
                );
            } else {
                assert_eq!(
                    blocks,
                    [Some(missing)],
                    "{closes} closes, lost from {at}: {told:?}"
                );
                assert_eq!(told[0].0.start, at);
            }
            most = most.max(missing);
        }
        assert!(most > 0, "data was lost in some of them");
    }
}

/// A lost close gone on behind: the later close's index lists nothing of it, and the count is told by the tail.
#[test]
fn a_lost_close_tells_how_many_data_blocks_went_with_it() {
    for closes in [1, 2] {
        let whole = closed(closes);
        let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
        let first = blocks_of(&whole, BlockKind::Index)[0];
        let tail = whole.len() - TAIL_LEN;
        let (mut none, mut some) = (0, 0);
        for at in boundaries(&whole)
            .into_iter()
            .filter(|b| (first + 1..=close).contains(b))
        {
            let missing = counted(&whole, at..close);
            let told = told(&gone_on(&without(&whole, at..tail)));
            let what = format!("{closes} closes, lost from {at}");
            if at == close {
                assert_eq!(told, [], "its index reads and lists all before it: {what}");
                continue;
            }
            assert_eq!(told, [(at..tail, Some(missing))], "{what}");
            none += usize::from(missing == 0);
            some += usize::from(missing > 0);
        }
        assert!(none > 0 && some > 0, "both kinds of loss: {none}, {some}");
    }
}

/// Bytes that count the reads made of them.
struct Read<'a> {
    bytes: &'a [u8],
    reads: Cell<usize>,
}

impl ByteSource for Read<'_> {
    type Error = <[u8] as ByteSource>::Error;

    fn size(&self) -> Result<u64, Self::Error> {
        self.bytes.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.reads.set(self.reads.get() + 1);
        self.bytes.read_at(offset, buf)
    }
}

#[test]
fn a_sound_piece_costs_no_read() {
    for closes in [1, 2] {
        let whole = closed(closes);
        let src = Read {
            bytes: &whole,
            reads: Cell::new(0),
        };
        let r = TapeReader::open(&src).unwrap();
        r.entries(0).unwrap();
        let before = src.reads.get();
        assert_eq!(r.lost_stretches(0).unwrap(), []);
        assert_eq!(src.reads.get(), before);
    }
}
