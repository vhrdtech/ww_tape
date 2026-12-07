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
/// block for the append head check and again for the head, its header and its whole each time.
const OPEN_READS: u64 = 6;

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
