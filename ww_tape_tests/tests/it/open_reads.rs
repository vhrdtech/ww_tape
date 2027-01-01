//! What a reader reads to open a tape of closed pieces by their tails, counted read by read.

use std::cell::Cell;

use ww_tape::reader::Found;
use ww_tape::{ByteSource, MemPieces, PieceTapes, TapeReader};
use ww_tape_fs::follow::FollowFrom;
use ww_tape_mux::MuxOptions;

use crate::follow::{OWNER, define, options, send};
use crate::pieces::{chain_in_memory, scratch};

/// Bytes that count the reads made of them and the bytes those gave.
struct Counted<'a> {
    bytes: &'a [u8],
    reads: Cell<u64>,
    read: Cell<u64>,
}

impl<'a> Counted<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: Cell::new(0),
            read: Cell::new(0),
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
        self.read.set(self.read.get() + buf.len() as u64);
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

/// The reads and bytes of [FollowFrom::after_close] on a closed piece of `chunks` chunks a track, and the bytes of its
/// longest block of data.
fn after_close_costs(chunks: u64) -> (u64, u64, u64) {
    let file = scratch(&format!("after-close-costs-{chunks}")).join("chain.wwt");
    let mut opts = options(0);
    opts.tapes = PieceTapes::One;
    let mux = ww_tape_fs::mux::create(&file, OWNER, 0, &[], opts, MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..chunks {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_dir_all(file.parent().unwrap()).unwrap();

    let src = Counted::new(&bytes);
    let r = TapeReader::open(&src).unwrap();
    assert_eq!(r.pieces().len(), 1);
    assert_eq!(r.pieces()[0].found, Found::Tail);
    let (reads, read) = (src.reads.get(), src.read.get());
    let from = FollowFrom::after_close(&r, 0).unwrap();
    assert!(from.is_some_and(|f| f.offset() == bytes.len() as u64));
    let (reads, read) = (src.reads.get() - reads, src.read.get() - read);
    let entries = r.entries(0).unwrap();
    assert!(entries.len() as u64 > chunks);
    let longest = entries.iter().filter(|e| e.kind.is_chunk()).map(|e| e.len);
    (reads, read, longest.max().unwrap().into())
}

/// A start after a close costs the same however long the piece's index is, give or take the block of data it reads.
/// Both pieces are long enough for the second copy of the definitions.
#[test]
fn a_start_after_a_close_reads_no_more_of_a_long_piece() {
    let (reads, read, block) = after_close_costs(1000);
    let (reads_long, read_long, block_long) = after_close_costs(8000);
    assert_eq!(reads, reads_long, "reads");
    assert!(
        read.abs_diff(read_long) <= block.max(block_long),
        "{read} bytes, then {read_long}"
    );
}
