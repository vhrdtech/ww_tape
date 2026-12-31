#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "a test fails by panicking and computes expected values freely"
)]
//! Pieces removed around a thousand kept ones: the rows and the memory follow the pieces kept, never those removed. A binary of its own, since it counts the heap.

use ww_tape::piece::ChainLink;
use ww_tape::{
    ChainOptions, CutPolicy, MemPieces, OwnerId, PieceChain, PieceTapes, SyncPolicy, TapeReader,
    WriterOptions,
};
use ww_tape_testalloc::{Counting, thread_heap_of};

#[global_allocator]
static ALLOC: Counting = Counting::new();

const OWNER: OwnerId = OwnerId([0x4d; 32]);
/// Pieces kept, each followed by a hole.
const KEPT: u64 = 1_000;
/// Pieces removed per hole, unless [HOLE_ENV] says otherwise.
const HOLE: u64 = 100;
/// The variable that sets another length of the holes: 1000 makes it 1,000,000 pieces removed, in about a minute.
const HOLE_ENV: &str = "WW_TAPE_HOLE_PIECES";
/// The heap the chain may take at most while it is written: the pieces of a hole and those kept, with the rows. The
/// memory a tape's bytes lie in is mapped outside it.
const HEAP_BYTES_MAX: usize = 8 << 20;
/// The heap a resume and the chain's report may take at most.
const READ_BYTES_MAX: usize = 8 << 20;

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

/// One of a thousand pieces is kept, as a rule keeps the parts around an event. The pieces removed leave 1,000
/// holes, a row each, however long they are; the chain resumes and reads whole.
#[test]
fn removed_pieces_cost_a_row_a_hole() {
    let hole = std::env::var(HOLE_ENV).map_or(HOLE, |n| n.parse().expect("a count of pieces"));
    let defs = ww_tape::Definitions::default();
    let mem = MemPieces::new();
    let ((), heap) = thread_heap_of(|| {
        let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options()).unwrap();
        for _ in 0..KEPT {
            // the kept piece, then those of the hole
            for _ in 0..=hole {
                c.cut_now(&defs).unwrap();
            }
            let gone: Vec<u64> = (c.seq() - hole..c.seq()).collect();
            c.name_removed(&gone).unwrap();
            c.cut_now(&defs).unwrap();
            let deleted = c.take_deletable().unwrap().delete_from(&mut mem.clone());
            assert_eq!(deleted.gone(), gone);
            c.deleted(deleted);
        }
        assert_eq!(c.holes().len() as u64, KEPT);
        c.close().unwrap();
    });
    assert!(heap.peak_bytes < HEAP_BYTES_MAX, "{heap:?}");

    let ((), heap) = thread_heap_of(|| {
        let (c, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, options()).unwrap();
        let pieces: u64 = c.holes().iter().map(|h| h.last - h.first + 1).sum();
        assert_eq!((c.holes().len() as u64, pieces), (KEPT, KEPT * hole));
        assert_eq!(c.unproven(), []);
        c.close().unwrap();
        let keys = mem.keys().unwrap();
        // the kept pieces, and those written while a hole's were deleted
        assert_eq!(keys.len() as u64, 2 * KEPT + 1);
        let summaries: Vec<_> = keys
            .iter()
            .map(|k| {
                let r = TapeReader::open(mem.get(k).unwrap().unwrap()).unwrap();
                r.summary(0).unwrap().unwrap()
            })
            .collect();
        let r = ww_tape::piece::check_chain(&summaries);
        let over = |l: &&ChainLink| **l == ChainLink::Removed { pieces: hole };
        assert_eq!(r.links.iter().filter(over).count() as u64, KEPT);
        assert!(r.is_whole(), "{:?}", r.end);
    });
    assert!(heap.peak_bytes < READ_BYTES_MAX, "{heap:?}");
}
