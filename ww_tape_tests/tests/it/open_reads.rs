//! What a reader reads to open a tape of closed pieces by their tails, counted read by read.

use std::cell::Cell;

use ww_tape::reader::Found;
use ww_tape::{ByteSource, MemPieces, TapeReader};

use crate::pieces::chain_in_memory;

/// Bytes that count the reads made of them.
struct Counted<'a> {
    bytes: &'a [u8],
    reads: Cell<u64>,
}

impl<'a> Counted<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: Cell::new(0),
        }
    }
}

impl ByteSource for Counted<'_> {
    type Error = ww_tape::reader::OutOfRange;

    fn size(&self) -> Result<u64, Self::Error> {
        self.bytes.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.reads.set(self.reads.get() + 1);
        self.bytes.read_at(offset, buf)
    }
}

/// A chain of closed pieces in memory, back to back.
fn closed_pieces() -> Vec<u8> {
    let mem = MemPieces::new();
    let keys = chain_in_memory(&mem);
    keys.iter()
        .map(|k| mem.get(k).unwrap().unwrap().to_vec().unwrap())
        .collect::<Vec<_>>()
        .concat()
}

/// Reads an open makes of each closed piece found by its tail: the tail, the close record it names, and the first
/// block's header. The close names the piece, so its head is read when first needed.
const OPEN_READS: u64 = 3;

#[test]
fn an_open_by_tails_reads_each_closed_piece_in_few_reads() {
    let bytes = closed_pieces();
    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    let n = r.pieces().len() as u64;
    assert!(n >= 4, "{n} pieces");
    assert!(r.pieces().iter().all(|p| p.found == Found::Tail));
    assert_eq!(src.reads.get(), n * OPEN_READS, "reads for {n} pieces");
}

#[test]
fn a_piece_head_is_read_once_when_first_needed() {
    let bytes = closed_pieces();
    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    let n = r.pieces().len() as u64;
    let opened = src.reads.get();
    let chain = r.chain().unwrap();
    assert!(chain.is_whole(), "{chain:?}");
    assert_eq!(src.reads.get(), opened + n, "one read a head");
    // a head once read is kept: summaries, lookups and the chain again read none
    for i in 0..r.pieces().len() {
        assert!(r.summary(i).unwrap().is_some());
        assert!(r.head(i).unwrap().head.is_some());
    }
    r.chain().unwrap();
    assert_eq!(src.reads.get(), opened + n, "heads kept");
}

#[test]
fn a_lookup_reads_its_piece_head_once() {
    let bytes = closed_pieces();
    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    let opened = src.reads.get();
    let first = r.entries(0).unwrap();
    let one = src.reads.get() - opened;
    let again = r.entries(0).unwrap();
    assert_eq!(first, again);
    let two = src.reads.get() - opened - one;
    // the second lookup reads what the first did but the head
    assert_eq!(one, two + 1, "{one} reads, then {two}");
    assert_eq!(r.summary(0).unwrap(), r.summary(0).unwrap());
    assert_eq!(src.reads.get() - opened, one + two, "the head kept");
}

/// Reads of `f` on `src`.
fn reads_of(src: &Counted<'_>, f: impl FnOnce()) -> u64 {
    let before = src.reads.get();
    f();
    src.reads.get() - before
}

/// A second lookup of a closed piece's pages or stretches reads no final index head: the first kept it. A final
/// index head takes 2 reads: its length, then the head.
#[test]
fn a_final_index_head_is_read_once() {
    let bytes = closed_pieces();
    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    r.head(0).unwrap();
    let first = reads_of(&src, || drop(r.piece_pages(0).unwrap()));
    let again = reads_of(&src, || drop(r.piece_pages(0).unwrap()));
    assert_eq!(first, again + 2, "{first} reads, then {again}");

    let (_, _, id) = crate::grid_starts::defs();
    let planned = crate::grid_starts::plan(4, 40, 8, &[]);
    let bytes = crate::grid_starts::one_piece(&planned, &[]);
    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    r.head(0).unwrap();
    let stretches = || assert_eq!(r.series_stretches(0, id).unwrap().unwrap().len(), 4);
    let first = reads_of(&src, stretches);
    let again = reads_of(&src, stretches);
    assert_eq!(first, again + 2, "{first} reads, then {again}");
    let pages = reads_of(&src, || drop(r.piece_pages(0).unwrap()));
    assert_eq!(pages, again, "each reads its rows alone: {pages}");
}
