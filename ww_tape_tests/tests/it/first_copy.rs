//! The first copy of a definition lies a sector past the end of the block that holds its first record (TRACK-12): any one
//! 4 KiB sector of a piece lost leaves a record of each definition, however long the definition is.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use ww_tape::{
    ChainOptions, CutPolicy, DefinitionKind, Definitions, FileBlocks, Layout, MemPieces, OwnerId,
    PieceChain, PieceStore, PieceTapes, Slot, SyncPolicy, TapeReader, TapeSink, TrackNum,
    WriterOptions,
};

use crate::definitions::{CLOCK, clock, hold, state};
use crate::long_bundles::definitions;
use crate::pieces::{chunk, column};

const OWNER: OwnerId = OwnerId([0x6c; 32]);
/// What a disk loses at once: [ww_tape::writer::near::COPY_FIRST].
pub(crate) const SECTOR: usize = 4 << 10;
/// The number of the state track.
const STATE: u32 = 1;
/// The length of a bundle as a large API has it: sixteen sectors, less than a block of puts.
const LONG: usize = 63_000;

/// Pieces of `chunks` chunks, each a tape of its own or all in one.
fn options(tapes: PieceTapes, chunks: u64) -> ChainOptions {
    ChainOptions {
        tapes,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            layout: Layout::UNALIGNED,
            ..Default::default()
        },
        cut: CutPolicy {
            chunks: exact_units::Count::new(chunks),
            ..Default::default()
        },
    }
}

/// Write the chunks `of` of the track of the long bundle.
fn write<F: PieceStore>(c: &mut PieceChain<F>, defs: &Definitions, of: Range<u64>) {
    for k in of {
        let (head, starts) = chunk(0, k);
        c.write_chunk(defs, &head, &column(&starts)).unwrap();
    }
}

/// The pieces of a closed chain of `chunks` chunks, cut every `per_piece`.
fn pieces(chunks: u64, per_piece: u64) -> Vec<Vec<u8>> {
    let mem = MemPieces::new();
    let options = options(PieceTapes::Each, per_piece);
    let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options).unwrap();
    write(&mut c, &definitions(&[LONG]), 0..chunks);
    let closed = c.close().unwrap();
    closed
        .into_iter()
        .map(|p| mem.get(&p.tape).unwrap().unwrap().to_vec().unwrap())
        .collect()
}

/// The blocks that hold records of each definition in `piece`.
pub(crate) fn records(piece: &[u8]) -> BTreeMap<Slot, Vec<Range<usize>>> {
    let entries = TapeReader::open(piece).unwrap().entries(0).unwrap();
    let mut out: BTreeMap<Slot, Vec<Range<usize>>> = BTreeMap::new();
    for e in &entries {
        if let Some(s) = e.state().filter(|s| s.slot.is_definition()) {
            let at = e.offset as usize;
            out.entry(s.slot).or_default().push(at..at + e.len as usize);
        }
    }
    out
}

/// The definitions `piece` gives a reader.
pub(crate) fn given(piece: &[u8]) -> BTreeSet<Slot> {
    let at = TapeReader::open(piece).unwrap().definitions_at(0, u64::MAX);
    at.unwrap().items.into_keys().collect()
}

/// A piece with a long definition, begun with its first use and carried over a cut, loses no definition to any one
/// sector of its blocks: no 4 KiB in a row hold parts of the first two records of one.
#[test]
fn no_sector_holds_both_records_of_a_long_definition() {
    let pieces = pieces(80, 40);
    assert_eq!(pieces.len(), 2);
    for (n, piece) in pieces.iter().enumerate() {
        let records = records(piece);
        assert!(records.len() >= 5, "{} definitions", records.len());
        for (slot, at) in &records {
            assert_eq!(at.len(), 2, "piece {n}: {slot:?} at {at:?}");
            assert!(
                at[1].start >= at[0].end + SECTOR,
                "piece {n}: {slot:?} at {at:?}"
            );
        }
        // past the last record lies data, then the index
        let end = records.values().map(|at| at[1].end).max().unwrap();
        let whole = given(piece);
        assert_eq!(whole.len(), records.len());
        for sector in (0..end).step_by(SECTOR) {
            let mut hurt = piece.clone();
            hurt[sector..sector + SECTOR].fill(0);
            assert_eq!(
                given(&hurt),
                whole,
                "piece {n}: the sector at {sector} lost"
            );
        }
    }
}

/// Under the default policy the first copy of a definition comes with the first call that starts a sector past the end of
/// the block holding its first record: not sooner and not later.
#[test]
fn the_first_copy_comes_with_the_first_call_a_sector_on() {
    // the first piece: a cut's carry and the call after it are one run
    let piece = pieces(80, 40).remove(0);
    let (mut calls, mut is_first) = (Vec::new(), true);
    let mut blocks = FileBlocks::new(&piece[..]);
    while let Some(b) = blocks.next_block() {
        let b = b.unwrap();
        let is_of_call = b.kind.holds_records() || b.chunk().is_some();
        let ends = b.flags & ww_tape::FLAG_WITH_NEXT == 0;
        if !is_of_call {
            continue;
        }
        if is_first {
            calls.push(blocks.offset() as usize);
        }
        is_first = ends;
    }
    for (slot, at) in records(&piece) {
        let due = calls.partition_point(|c| *c < at[0].end + SECTOR);
        let call = calls[due]..calls[due + 1];
        assert!(call.contains(&at[1].start), "{slot:?}: {at:?}, {call:?}");
    }
}

/// A long item put by the call that uses a definition doesn't bring the definition's copy near: the copy would lie before
/// the item, right behind the first record.
#[test]
fn a_long_item_put_with_a_use_brings_no_copy_early() {
    let mem = MemPieces::new();
    let options = options(PieceTapes::Each, 0);
    let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options).unwrap();
    let batch = [clock(CLOCK), state(STATE)];
    let mut defs = Definitions::new();
    hold(&mut defs, &batch).unwrap();
    for k in 0..8u8 {
        let item = [k; 2 * SECTOR];
        c.put(&defs, TrackNum::new(STATE), i64::from(k), &item)
            .unwrap();
    }
    let piece = c.close().unwrap().remove(0);
    let piece = mem.get(&piece.tape).unwrap().unwrap().to_vec().unwrap();
    let records = records(&piece);
    assert_eq!(records.len(), 4, "{records:?}");
    for (slot, at) in records {
        assert_eq!(at.len(), 2, "{slot:?} at {at:?}");
        assert!(at[1].start >= at[0].end + SECTOR, "{slot:?} at {at:?}");
    }
}

/// A piece that ends sooner than a sector past a definition holds it once: its close writes only copies that are due.
#[test]
fn a_piece_that_ends_within_a_sector_holds_a_definition_once() {
    let bundle = |piece: &[u8]| {
        let records = records(piece);
        let is_bundle = |s: &&Slot| {
            matches!(
                s,
                Slot::Own {
                    kind: DefinitionKind::Bundle,
                    ..
                }
            )
        };
        records[records.keys().find(is_bundle).unwrap()].clone()
    };
    let once = bundle(&pieces(3, 40).remove(0));
    assert_eq!(once.len(), 1, "{once:?}");
    // the first piece length with the copy: it comes with the first chunk a sector past the block
    let twice = (3..40)
        .map(|n| pieces(n, 40).remove(0))
        .find(|p| bundle(p).len() == 2);
    let at = bundle(&twice.expect("a copy"));
    let late = at[1].start - (at[0].end + SECTOR);
    assert!(
        late < 1024,
        "{late} bytes past a sector on, at the next chunk"
    );
}

/// A writer resumed at any block of the piece writes the copies where the writer before the crash would have.
#[test]
fn a_resume_writes_the_first_copy_at_the_same_place() {
    let chunks = 24;
    let defs = definitions(&[LONG]);
    let options = || options(PieceTapes::One, 0);
    let mem = MemPieces::new();
    let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options()).unwrap();
    write(&mut c, &defs, 0..chunks);
    c.close().unwrap();
    let whole = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    let mut blocks = FileBlocks::new(&whole[..]);
    let (mut held, mut cuts) = (0, Vec::new());
    while let Some(Ok(b)) = blocks.next_block() {
        let is_chunk = b.chunk().is_some();
        cuts.push((blocks.offset() as usize, held));
        held += u64::from(is_chunk);
        if held == chunks {
            break;
        }
    }
    assert!(cuts.len() > chunks as usize, "{} blocks", cuts.len());
    // the first is the piece head
    for (end, held) in cuts.into_iter().skip(1) {
        let mem = MemPieces::new();
        let mut sink = mem.create_whole(&0).unwrap();
        sink.write_all(&whole[..end]).unwrap();
        drop(sink);
        let (mut c, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, options()).unwrap();
        write(&mut c, &defs, held..chunks);
        c.close().unwrap();
        let resumed = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
        assert!(records(&resumed) == records(&whole), "cut at {end}");
    }
}
