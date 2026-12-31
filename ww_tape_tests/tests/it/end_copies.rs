//! The first copies due where a piece ends (TRACK-12): a close and a cut write them before the index, so a piece whose
//! definitions lie before one long block of data loses none to any one 4 KiB sector.

use std::collections::{BTreeMap, BTreeSet};

use exact_units::{Bytes, Count};
use ww_tape::writer::end_copies::END_COPIES_RUN_MAX;
use ww_tape::{
    BlockKind, BlockWriter, ChainOptions, ClockNum, ClockTime, CutPolicy, Definitions,
    FLAG_WITH_NEXT, FileBlocks, GroupItem, GroupPut, Layout, MemPieces, MemSink, NearPolicy,
    OwnerId, PieceChain, PieceTapes, Recovery, SeriesGrid, Slot, StatePolicy, SyncPolicy,
    TapeReader, TapeSink, TapeWriter, TrackNum, WriterOptions,
};
use ww_tape_mux::{GridOptions, MuxOptions, TapeMux};

use crate::definitions::{CLOCK, clock, hold, state};
use crate::first_copy::{SECTOR, given, records};
use crate::long_bundles::definitions;
use crate::mux_handles;
use crate::reclose::{close, closes};
use crate::reopened::{begin, options, reopen};

const OWNER: OwnerId = OwnerId([0x6e; 32]);
/// The length of a bundle as a large API has it.
const LONG: usize = 63_000;
/// A bundle that lies with the other definitions in one sector.
const SHORT: usize = 40;

/// Write one record of `len` bytes at `tick` on track `t`.
fn record<S: TapeSink>(
    w: &mut TapeWriter<S>,
    defs: &Definitions,
    t: u32,
    (tick, len): (i64, usize),
) {
    let block = record_block(w.next_id(), t, tick, len);
    w.write_block(defs, &block).unwrap();
}

fn record_block(id: ww_tape::BlockId, t: u32, tick: i64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len + 256];
    let c = ClockNum::new(CLOCK);
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id, &[c]).unwrap();
    b.push(TrackNum::new(t), ClockTime::new(c, tick), &[&vec![7; len]])
        .unwrap();
    let n = b.finish();
    buf.truncate(n);
    buf
}

/// Every definition of `piece` lies in it twice, a sector apart, and none is lost to any one sector up to the last copy.
fn loses_none(piece: &[u8]) {
    let records = records(piece);
    assert!(records.len() >= 4, "{} definitions", records.len());
    for (slot, at) in &records {
        assert_eq!(at.len(), 2, "{slot:?} at {at:?}");
        assert!(at[1].start >= at[0].end + SECTOR, "{slot:?} at {at:?}");
    }
    assert!(TapeReader::open(piece).unwrap().verify(0).unwrap().holds);
    let whole = given(piece);
    assert_eq!(whole.len(), records.len());
    for sector in (0..piece.len()).step_by(SECTOR) {
        let mut hurt = piece.to_vec();
        hurt[sector..sector + SECTOR].fill(0);
        assert_eq!(found(&hurt), whole, "the sector at {sector} lost");
    }
}

/// The definitions a reader finds in the damaged `piece`: by its index, else, where a part of that is lost, in the
/// blocks a salvage reads.
fn found(piece: &[u8]) -> BTreeSet<Slot> {
    if let Ok(at) = TapeReader::open(piece).unwrap().definitions_at(0, u64::MAX) {
        return at.items.into_keys().collect();
    }
    let mut out = BTreeSet::new();
    let mut blocks = FileBlocks::with_recovery(piece, Recovery::Resync);
    while let Some(b) = blocks.next_block() {
        let Ok(b) = b else { continue };
        if b.is_repeat() {
            out.extend(
                b.records()
                    .flatten()
                    .filter_map(|r| Slot::of(r.track, r.item, false)),
            );
        }
    }
    out
}

/// A closed piece of one record of `len` bytes behind a bundle of `bundle` bytes.
fn one_record(bundle: usize, len: usize) -> Vec<u8> {
    let mut w = begin();
    record(&mut w, &definitions(&[bundle]), 1, (0, len));
    close(w)
}

#[test]
fn a_piece_of_one_long_block_loses_no_definition_to_a_sector() {
    loses_none(&one_record(LONG, 3 * SECTOR));
}

/// Nothing due, nothing written: the piece is what it is without copies.
#[test]
fn a_piece_that_ends_within_a_sector_grows_by_nothing() {
    let bytes = one_record(SHORT, SECTOR / 2);
    assert!(records(&bytes).values().all(|at| at.len() == 1));
    let mut w = begin();
    w.set_near_policy(never());
    record(&mut w, &definitions(&[SHORT]), 1, (0, SECTOR / 2));
    assert!(close(w) == bytes);
}

fn never() -> NearPolicy {
    NearPolicy {
        copy_first: Bytes::new(u64::MAX),
        copy_spacing: Bytes::new(u64::MAX),
        ..NearPolicy::default()
    }
}

/// Policies without copies get none where the piece ends either.
#[test]
fn a_policy_without_copies_writes_none() {
    let defs = definitions(&[LONG]);
    let mut w = begin();
    w.set_near_policy(never());
    record(&mut w, &defs, 1, (0, 3 * SECTOR));
    assert!(records(&close(w)).values().all(|at| at.len() == 1));

    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let definitions = StatePolicy {
        copies: Count::new(0),
        ..StatePolicy::DEFAULT
    };
    w.set_layout(Layout {
        definitions,
        ..Layout::UNALIGNED
    })
    .unwrap();
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    record(&mut w, &defs, 1, (0, 3 * SECTOR));
    assert!(records(&close(w)).values().all(|at| at.len() == 1));
}

/// The definitions of a tiny piece, closed before they were due, get their copy where a later close ends the piece, and
/// a hundred closes with a record between add no other.
#[test]
fn a_hundred_closes_write_one_copy() {
    let defs = definitions(&[SHORT]);
    let mut bytes = one_record(SHORT, 16);
    assert!(records(&bytes).values().all(|at| at.len() == 1));
    for k in 1..=100 {
        let mut w = reopen(&bytes);
        record(&mut w, &defs, 1, (k, 100));
        bytes = close(w);
    }
    assert_eq!(closes(&bytes).len(), 101);
    loses_none(&bytes);

    // the same writer going on after each close
    let mut w = begin();
    let tape = w.sink().tape();
    for k in 0..=100 {
        record(&mut w, &defs, 1, (k, 100));
        w = w.close_and_go_on().unwrap().0;
    }
    w.close().unwrap();
    loses_none(&tape.to_vec().unwrap());

    // a piece closed again with nothing written stays as it is
    assert!(close(reopen(&bytes)) == bytes);
}

/// One long record after a tiny closed piece: the definitions before the close, near for the record's puts, get
/// their copy where the piece ends.
#[test]
fn a_definition_before_a_close_is_copied_at_the_next_end() {
    let mut w = reopen(&one_record(SHORT, 16));
    record(&mut w, &definitions(&[SHORT]), 1, (1, 3 * SECTOR));
    loses_none(&close(w));
}

/// Where the runs of the piece's end start: the piece's length before its close.
fn end_of_data(whole: &[u8]) -> usize {
    records(whole).values().map(|at| at[1].start).min().unwrap()
}

/// A crash at any byte of the end resumes and closes to the same definitions, the copies written once.
#[test]
fn a_crash_at_any_byte_of_the_end_writes_the_copies_once() {
    // a short bundle: every byte of the end is cut
    let mut w = begin();
    record(&mut w, &definitions(&[SHORT]), 1, (0, 3 * SECTOR));
    let whole = close(w);
    let want = records(&whole);
    assert!(want.values().all(|at| at.len() == 2), "{want:?}");
    let from = end_of_data(&whole);
    let mut same = 0;
    for cut in from..whole.len() {
        let bytes = close(reopen(&whole[..cut]));
        assert!(records(&bytes) == want, "cut at {cut}");
        same += usize::from(bytes == whole);
    }
    assert!(same > 0, "a resume before the index gives the same bytes");
}

/// More than one run holds: every definition is copied, in runs of a bounded length.
#[test]
fn more_copies_than_one_run_holds_go_into_further_runs() {
    let lens: Vec<usize> = (0..40).map(|k| LONG + k).collect();
    let defs = definitions(&lens);
    let mut w = begin();
    let tracks: Vec<TrackNum> = (1..=40).map(TrackNum::new).collect();
    w.put_definitions(&defs, &tracks).unwrap();
    record(&mut w, &defs, 1, (0, 3 * SECTOR));
    // the definitions lie behind the call, all but the last ones due in it: a piece of one call has them due at its end
    let bytes = close(w);
    assert!(records(&bytes).values().all(|at| at.len() == 2));

    let mut w = begin();
    w.put_definitions(&defs, &tracks).unwrap();
    let bytes = close(w);
    let records = records(&bytes);
    let once = records.values().filter(|at| at.len() == 1).count();
    assert!(once <= 2, "{once} definitions within a sector of the end");
    assert!(records.values().all(|at| at.len() <= 2));
    let first = records
        .values()
        .filter_map(|at| at.get(1))
        .map(|r| r.start)
        .min();
    let (runs, longest) = runs_from(&bytes, first.unwrap());
    assert!(runs >= 3, "{runs} runs");
    let max = END_COPIES_RUN_MAX.get() as usize;
    assert!(longest <= max + (64 << 10), "a run of {longest} bytes");
}

/// The runs of blocks of puts of `bytes` from `from` on, and the length of the longest.
fn runs_from(bytes: &[u8], from: usize) -> (usize, usize) {
    let mut blocks = FileBlocks::new(bytes);
    let (mut runs, mut run, mut longest) = (0, 0, 0);
    while let Some(Ok(b)) = blocks.next_block() {
        let (len, flags, is_repeat) = (b.bytes().len(), b.flags, b.is_repeat());
        if (blocks.offset() as usize) < from || !is_repeat {
            continue;
        }
        run += len;
        longest = longest.max(run);
        if flags & FLAG_WITH_NEXT == 0 {
            runs += 1;
            run = 0;
        }
    }
    (runs, longest)
}

/// How often each state item lies in `piece`, by slot.
fn states(piece: &[u8]) -> BTreeMap<Slot, usize> {
    let mut out = BTreeMap::new();
    for e in TapeReader::open(piece).unwrap().entries(0).unwrap() {
        if let Some(s) = e.state().filter(|s| !s.slot.is_definition()) {
            *out.entry(s.slot).or_default() += 1;
        }
    }
    out
}

/// A plain state item gets its copy with its time and track; the items of a group and keyed ones get none, and no copy
/// lies between a group's blocks.
#[test]
fn a_state_item_is_copied_and_a_group_and_a_key_are_not() {
    let mut defs = Definitions::new();
    hold(&mut defs, &[clock(CLOCK), state(1), state(2), state(3)]).unwrap();
    let mut w = begin();
    w.put(&defs, TrackNum::new(1), 5, b"alone").unwrap();
    let long = vec![9u8; 200_000];
    let puts = [(2, &b"small"[..]), (3, &long[..])].map(|(t, item)| GroupPut {
        track: TrackNum::new(t),
        ticks: 7,
        item: GroupItem::State(item),
    });
    w.put_group(&defs, &puts).unwrap();
    let bytes = close(w);
    let of = |t| Slot::State {
        track: TrackNum::new(t),
    };
    assert_eq!(
        states(&bytes),
        BTreeMap::from([(of(1), 2), (of(2), 1), (of(3), 1)])
    );
    let r = TapeReader::open(&bytes[..]).unwrap();
    let item = r.state_at(0, of(1), u64::MAX).unwrap().item.unwrap();
    assert_eq!((&item.item[..], item.at.unwrap().ticks), (&b"alone"[..], 5));
    // the copies come after the group's last block
    let mut blocks = FileBlocks::new(&bytes[..]);
    let mut grouped = Vec::new();
    while let Some(Ok(b)) = blocks.next_block() {
        grouped.push(b.flags & ww_tape::FLAG_GROUP != 0);
    }
    let runs = grouped.chunk_by(|a, b| a == b).filter(|r| r[0]).count();
    assert_eq!(runs, 1, "one group, its blocks together");
}

#[test]
fn a_key_gets_no_copy_where_the_piece_ends() {
    let defs = crate::keyed::defs();
    let mut w = begin();
    let long = vec![3u8; 3 * SECTOR];
    w.put_key(&defs, crate::keyed::KEYED, 0, b"/a", b"1")
        .unwrap();
    w.put_key(&defs, crate::keyed::KEYED, 1, b"/b", &long)
        .unwrap();
    let bytes = close(w);
    assert!(states(&bytes).values().all(|n| *n == 1));
    assert!(records(&bytes).values().all(|at| at.len() == 2));
}

/// A definition of a closed piece whose block no longer reads gets no copy at the next close, which names it as lost.
#[test]
fn a_record_that_does_not_read_is_not_copied() {
    let defs = definitions(&[SHORT, LONG]);
    let mut w = begin();
    w.put_definitions(&defs, &[TrackNum::new(2)]).unwrap();
    let mut bytes = close(w);
    let long = |at: &&Vec<std::ops::Range<usize>>| at[0].len() > LONG;
    let at = records(&bytes).values().find(long).unwrap().clone();
    assert_eq!(at.len(), 1, "not due at the first close");
    bytes[at[0].start + SECTOR..][..SECTOR].fill(0);
    let mut w = reopen(&bytes);
    record(&mut w, &defs, 1, (0, 3 * SECTOR));
    let bytes = close(w);
    assert_eq!(records(&bytes).values().find(long).unwrap(), &at);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert!(r.pieces()[0].is_closed());
    let lost = r.definitions_at(0, u64::MAX).unwrap().lost;
    assert_eq!(lost.len(), 1, "{lost:?}");
}

/// Each piece a chain cuts ends with its copies, in tapes of their own and all in one, and the next one carries on.
#[test]
fn a_cut_piece_loses_no_definition_to_a_sector() {
    let defs = definitions(&[LONG]);
    for tapes in [PieceTapes::Each, PieceTapes::One] {
        let mem = MemPieces::new();
        let options = ChainOptions {
            tapes,
            writer: options(),
            cut: CutPolicy::default(),
        };
        let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options).unwrap();
        for k in 0..3 {
            let id = c.writer().unwrap().next_id();
            c.write_block(&defs, &record_block(id, 1, k, 3 * SECTOR))
                .unwrap();
            if k < 2 {
                c.cut_now(&defs).unwrap();
            }
        }
        let closed = c.close().unwrap();
        assert_eq!(closed.len(), 3);
        for p in closed {
            let tape = mem.get(&p.tape).unwrap().unwrap().to_vec().unwrap();
            let at = p.piece.start as usize;
            loses_none(&tape[at..at + p.piece.len as usize]);
        }
    }
}

/// A series track of one chunk through the mux, its summary blocks deferred to the close: the definitions and the chunk's
/// own samples outlive the loss of any one sector that holds a definition.
#[test]
fn a_mux_piece_of_one_chunk_loses_no_definition() {
    let mem = MemPieces::new();
    let chain = ChainOptions {
        writer: WriterOptions {
            sync: SyncPolicy::None,
            ..WriterOptions::default()
        },
        ..ChainOptions::default()
    };
    let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], chain, MuxOptions::default()).unwrap();
    let c = mux.define_clock(mux_handles::clock()).unwrap();
    let track = mux.define_track(mux_handles::series_track(c)).unwrap();
    let options = GridOptions {
        chunk_steps: 32_768,
        latency: None,
        ..GridOptions::default()
    };
    let mut series = mux.grid::<i16>(track, options).unwrap();
    series
        .regrid(SeriesGrid::start(0, 0, exact_units::Magnitude::ONE))
        .unwrap();
    let samples: Vec<i16> = (0..30_000).map(|k: i32| (k * 37 % 2000) as i16).collect();
    series.push(&samples).unwrap();
    drop(series);
    mux.close().unwrap();
    let piece = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    let r = TapeReader::open(&piece[..]).unwrap();
    let entries = r.entries(0).unwrap();
    let of = |k: fn(&BlockKind) -> bool| entries.iter().filter(|e| k(&e.kind)).count();
    assert_eq!(of(|k| *k == BlockKind::Series), 1, "one chunk");
    assert!(of(|k| k.is_summary()) > 0, "summary blocks");
    loses_none(&piece);
}

/// The same calls give the same bytes.
#[test]
fn the_same_calls_give_the_same_bytes() {
    assert!(one_record(LONG, 3 * SECTOR) == one_record(LONG, 3 * SECTOR));
}
