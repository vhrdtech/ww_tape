//! The summary trees of a piece written on after a stop: each item of it is in one node per level, wherever the writer
//! before stopped (MUX-2), also when the next one asks for summary blocks of another size (MUX-8).

use std::collections::BTreeMap;

use exact_units::Bytes;
use ww_tape::index::IndexPolicy;
use ww_tape::{
    Block, BlockKind, ChainOptions, ItemNum, Layout, MemPieces, OwnerId, PieceTapes, SeriesGrid,
    SyncPolicy, TapeReader, TrackId, TrackNum, WriterOptions,
};
use ww_tape_mux::{
    CallError, Event, EventsHandle, EventsOptions, GridHandle, GridOptions, MuxError, MuxOptions,
    SummaryBlockBytes, TapeMux,
};

use crate::mux_handles::{clock, events_track, series_track};
use crate::mux_multi::{next_item, pieces, plant};
use crate::mux_resume::sample;
use crate::resume::cut_points;

const OWNER: OwnerId = OwnerId([0x53; 32]);
/// Items of the events track per step: 32 nodes of level 0.
const EVENTS: u64 = 65_536;
/// Samples of the series per step: 64 nodes of level 0.
const SAMPLES: u64 = 16_384;
/// Steps the first writer writes, then those the second ends the piece after, and all of them.
const FIRST: u64 = 4;
const CUT: u64 = 6;
const ALL: u64 = 8;

/// The most bytes of a summary block of the events track and of the series; None leaves the default.
type Sizes = (Option<Of>, Option<Of>);
/// The most bytes of a block of level 0 and of one of a level above.
type Of = (u32, u32);
const SMALL: Sizes = (Some((512, 512)), None);
const LARGE: Sizes = (None, Some((8192, 8192)));
/// Both tracks in blocks of 2 KiB, the default, of 16 KiB and of 64 KiB.
const OF_2K: Sizes = (Some((2 << 10, 2 << 10)), Some((2 << 10, 2 << 10)));
const OF_16K: Sizes = (Some((16 << 10, 16 << 10)), Some((16 << 10, 16 << 10)));
/// Level 0 in blocks of 16 KiB, the levels above in blocks of 2 KiB.
const OF_16K_2K: Sizes = (Some((16 << 10, 2 << 10)), Some((16 << 10, 2 << 10)));
const OF_64K: Sizes = (Some((64 << 10, 64 << 10)), Some((64 << 10, 64 << 10)));

fn options(layout: Layout) -> ChainOptions {
    ChainOptions {
        writer: WriterOptions {
            sync: SyncPolicy::None,
            index: IndexPolicy::NONE,
            layout,
            ..WriterOptions::default()
        },
        tapes: PieceTapes::Each,
        ..ChainOptions::default()
    }
}

/// Item `i` of the events track: a span with flags.
fn event(i: u64) -> Event<'static> {
    let start = i as i64 * 10;
    Event {
        start,
        end: start + 3,
        flags: 1,
        payload: &[],
        values: &[],
    }
}

struct Run {
    mux: TapeMux<MemPieces>,
    events: EventsHandle<MemPieces>,
    series: GridHandle<MemPieces, i16>,
    ids: [TrackId; 2],
    /// The next item of each track
    next: [u64; 2],
}

/// Define the clock and both tracks on `mux`, the same way each time, with blocks of `sizes`; their numbers and ids.
fn define(mux: &TapeMux<MemPieces>, sizes: Sizes) -> ([TrackNum; 2], [TrackId; 2]) {
    let c = mux.define_clock(clock()).unwrap();
    let (e, s) = (events_track(1, c), series_track(c));
    let ids = [e.key.id(), s.key.id()];
    let numbers = [mux.define_track(e).unwrap(), mux.define_track(s).unwrap()];
    for (n, bytes) in numbers.into_iter().zip([sizes.0, sizes.1]) {
        if let Some((lowest, above)) = bytes {
            let bytes = SummaryBlockBytes {
                lowest: Bytes::new(lowest),
                above: Bytes::new(above),
            };
            mux.set_summary_block_bytes(n, bytes).unwrap();
        }
    }
    (numbers, ids)
}

impl Run {
    /// Both tracks on `mux`, on from the items `next` gives of each.
    fn on(mux: TapeMux<MemPieces>, sizes: Sizes, next: impl Fn(TrackId) -> u64) -> Self {
        let (numbers, ids) = define(&mux, sizes);
        let next = ids.map(next);
        let events = mux
            .events(
                numbers[0],
                EventsOptions {
                    chunk_items: 16_384,
                    latency: None,
                    first_item: ItemNum::new(next[0]),
                    ..EventsOptions::default()
                },
            )
            .unwrap();
        let mut series = mux
            .grid::<i16>(
                numbers[1],
                GridOptions {
                    chunk_steps: 1024,
                    latency: None,
                    first_item: ItemNum::new(next[1]),
                    first_tick: next[1] as i64 * 1000,
                    ..GridOptions::default()
                },
            )
            .unwrap();
        series
            .regrid(SeriesGrid::start(0, 0, exact_units::Magnitude::ONE))
            .unwrap();
        Self {
            mux,
            events,
            series,
            ids,
            next,
        }
    }

    fn create(mem: &MemPieces, layout: Layout, sizes: Sizes) -> Self {
        let mux = TapeMux::create(
            mem.clone(),
            OWNER,
            0,
            &[],
            options(layout),
            MuxOptions::default(),
        )
        .unwrap();
        Self::on(mux, sizes, |_| 0)
    }

    /// The items of both tracks up to the end of step `steps`, all placed.
    fn write(&mut self, steps: u64) {
        while self.next[0] < steps * EVENTS || self.next[1] < steps * SAMPLES {
            let [e, s] = self.next;
            let events = e..(e / EVENTS + 1).min(steps) * EVENTS;
            let items: Vec<Event<'_>> = events.clone().map(event).collect();
            self.events.push_all(&items).unwrap();
            let samples = s..(s / SAMPLES + 1).min(steps) * SAMPLES;
            let values: Vec<i16> = samples.clone().flat_map(sample).collect();
            self.series.push(&values).unwrap();
            self.next = [events.end.max(e), samples.end.max(s)];
        }
        self.events.flush().unwrap();
        self.series.flush().unwrap();
    }

    fn close(self) {
        self.events.finish().unwrap();
        self.series.finish().unwrap();
        self.mux.close().unwrap();
    }
}

/// The items a summary block covers, from the first to one past the last, by track and level.
type Covered = BTreeMap<(TrackId, u8), Vec<(u64, u64)>>;

/// What the summary blocks of `piece` cover, and each track's chunks, in item order.
fn covered(piece: &[u8]) -> (Covered, BTreeMap<TrackId, Vec<(u64, u64)>>) {
    let r = TapeReader::open(piece).unwrap();
    let mut entries: Vec<_> = (0..r.pieces().len())
        .flat_map(|i| r.entries(i).unwrap())
        .collect();
    entries.sort_by_key(|e| e.offset);
    entries.dedup_by_key(|e| e.offset);
    let (mut blocks, mut chunks) = (Covered::new(), BTreeMap::new());
    for e in entries {
        let at = e.offset as usize;
        if e.kind.is_summary() {
            let block = Block::read(&piece[at..at + e.len as usize]).unwrap();
            let h = block.summary_head().unwrap();
            let first = h.first_item.get();
            blocks
                .entry((h.track_id, h.level))
                .or_default()
                .push((first, first + h.items));
        } else if matches!(e.kind, BlockKind::Events | BlockKind::Series) {
            chunks
                .entry(e.track_id)
                .or_insert_with(Vec::new)
                .push((e.first_item.get(), e.end_item().get()));
        }
    }
    for runs in blocks.values_mut().chain(chunks.values_mut()) {
        runs.sort_unstable();
    }
    (blocks, chunks)
}

/// Each item of `piece` is in one node per level at most, and in one of level 0.
fn check(piece: &[u8], ids: [TrackId; 2], what: &str) {
    let (blocks, chunks) = covered(piece);
    for ((track, level), runs) in &blocks {
        for w in runs.windows(2) {
            assert!(
                w[0].1 <= w[1].0,
                "{what}: items in two blocks of level {level} of {track:?}: {:?} and {:?}",
                w[0],
                w[1]
            );
        }
    }
    for id in ids {
        let of = &blocks[&(id, 0)];
        let whole = (chunks[&id][0].0, chunks[&id].last().unwrap().1);
        assert_eq!(
            of.iter().map(|(a, b)| b - a).sum::<u64>(),
            whole.1 - whole.0,
            "{what}: items without a node of level 0, of {id:?}"
        );
    }
}

/// A writer of blocks of `before` stops at every block boundary of its piece, at bytes between and after its close.
/// One that asks for `after` goes on in the piece, cuts and writes another.
fn resumed_in_another_size(layout: Layout, before: Sizes, after: Sizes) {
    let mem = MemPieces::new();
    let mut run = Run::create(&mem, layout, before);
    run.write(FIRST);
    run.close();
    let piece = pieces(&mem).remove(0);

    let mem = MemPieces::new();
    let mut run = Run::create(&mem, layout, after);
    run.write(CUT);
    run.mux.cut().unwrap();
    run.write(ALL);
    run.close();
    let fresh = pieces(&mem);
    let want = covered(&fresh[1]).0;
    assert_ne!(
        covered(&piece).0,
        covered(&fresh[0]).0,
        "the sizes make other blocks"
    );

    for at in cut_points(&piece, 40) {
        let what = format!(
            "{layout:?} {before:?} to {after:?}, stopped at {at} of {}",
            piece.len()
        );
        let mem = plant(&[], &piece[..at]);
        let (mux, resumed) = TapeMux::resume(
            mem.clone(),
            OWNER,
            0,
            options(layout),
            MuxOptions::default(),
        )
        .unwrap();
        let done = if at == piece.len() {
            std::slice::from_ref(&piece)
        } else {
            &[]
        };
        let mut run = Run::on(mux, after, |id| next_item(done, &resumed.entries, id));
        run.write(CUT);
        run.mux.cut().unwrap();
        run.write(ALL);
        let ids = run.ids;
        run.close();
        let got = pieces(&mem);
        assert_eq!(got.len(), 2, "{what}");
        check(&got[0], ids, &what);
        check(&got[1], ids, &what);
        assert_eq!(covered(&got[1]).0, want, "{what}: the size asked for");
    }
}

#[test]
fn a_piece_of_small_blocks_goes_on_under_a_writer_of_large_ones() {
    resumed_in_another_size(Layout::UNALIGNED, SMALL, LARGE);
}

#[test]
fn an_aligned_piece_of_small_blocks_goes_on_under_a_writer_of_large_ones() {
    resumed_in_another_size(Layout::ALIGNED, SMALL, LARGE);
}

#[test]
fn a_piece_of_large_blocks_goes_on_under_a_writer_of_small_ones() {
    resumed_in_another_size(Layout::UNALIGNED, LARGE, SMALL);
}

#[test]
fn an_aligned_piece_of_large_blocks_goes_on_under_a_writer_of_small_ones() {
    resumed_in_another_size(Layout::ALIGNED, LARGE, SMALL);
}

#[test]
fn a_piece_of_2k_blocks_goes_on_in_16k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_2K, OF_16K);
}

#[test]
fn a_piece_of_16k_blocks_goes_on_in_2k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_16K, OF_2K);
}

#[test]
fn a_piece_of_2k_blocks_goes_on_in_16k_at_level_0_alone() {
    resumed_in_another_size(Layout::UNALIGNED, OF_2K, OF_16K_2K);
}

#[test]
fn a_piece_of_16k_blocks_at_level_0_alone_goes_on_in_2k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_16K_2K, OF_2K);
}

#[test]
fn a_piece_of_16k_blocks_goes_on_with_small_ones_above_level_0() {
    resumed_in_another_size(Layout::UNALIGNED, OF_16K, OF_16K_2K);
}

#[test]
fn a_piece_of_2k_blocks_goes_on_in_64k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_2K, OF_64K);
}

#[test]
fn a_piece_of_64k_blocks_goes_on_in_2k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_64K, OF_2K);
}

#[test]
fn a_piece_of_16k_blocks_goes_on_in_64k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_16K, OF_64K);
}

#[test]
fn a_piece_of_64k_blocks_goes_on_in_16k() {
    resumed_in_another_size(Layout::UNALIGNED, OF_64K, OF_16K);
}

/// Resume the piece `torn` with blocks of `sizes`, write both tracks to the end of step `steps` and close, or stop
/// unclosed; the bytes of the piece.
fn go_on(torn: &[u8], sizes: Sizes, steps: u64) -> (Vec<u8>, [TrackId; 2]) {
    let mem = plant(&[], torn);
    let options = options(Layout::UNALIGNED);
    let (mux, resumed) =
        TapeMux::resume(mem.clone(), OWNER, 0, options, MuxOptions::default()).unwrap();
    let done: Vec<Vec<u8>> = resumed.after_close.iter().map(|_| torn.to_vec()).collect();
    let mut run = Run::on(mux, sizes, |id| next_item(&done, &resumed.entries, id));
    run.write(steps);
    let ids = run.ids;
    run.close();
    (pieces(&mem).remove(0), ids)
}

/// A writer stopped inside the end of its piece, whose last summary blocks are partial, and going on with more items:
/// the trees that ended there are not grown over their last blocks. Stopped in the end of the piece again, too.
#[test]
fn a_piece_stopped_in_its_end_goes_on_in_trees_of_their_own() {
    let sizes = (None, None);
    let mem = MemPieces::new();
    let mut run = Run::create(&mem, Layout::UNALIGNED, sizes);
    run.write(FIRST);
    // a few items more: the last blocks of both trees are partial
    let (e, s) = (FIRST * EVENTS, FIRST * SAMPLES);
    let more: Vec<i16> = (s..s + SAMPLES / 2 + 1024).flat_map(sample).collect();
    run.series.push(&more).unwrap();
    run.events.push_all(&[event(e)]).unwrap();
    run.close();
    let piece = pieces(&mem).remove(0);
    let last_chunk = |piece: &[u8]| {
        let r = TapeReader::open(piece).unwrap();
        let of = (0..r.pieces().len()).flat_map(|i| r.entries(i).unwrap());
        let chunks = of.filter(|e| matches!(e.kind, BlockKind::Events | BlockKind::Series));
        chunks.map(|e| e.offset).max().unwrap() as usize
    };
    let end = last_chunk(&piece);
    let mut stops = 0;
    for at in cut_points(&piece, 0).into_iter().filter(|at| *at > end) {
        let what = format!("stopped at {at} of {}", piece.len());
        let (twice, ids) = go_on(&piece[..at], sizes, FIRST + 1);
        check(&twice, ids, &what);
        let end = last_chunk(&twice);
        for at in cut_points(&twice, 0).into_iter().filter(|at| *at > end) {
            let (thrice, ids) = go_on(&twice[..at], sizes, FIRST + 2);
            check(&thrice, ids, &format!("{what}, then at {at}"));
            stops += 1;
        }
    }
    assert!(stops > 20, "{stops} stops");
}

/// The size of the levels above is no other than asked for with a size of its own for level 0.
#[test]
fn level_0_alone_takes_the_larger_blocks() {
    let of = |sizes: Sizes| {
        let mem = MemPieces::new();
        let mut run = Run::create(&mem, Layout::UNALIGNED, sizes);
        run.write(ALL);
        let ids = run.ids;
        run.close();
        (covered(&pieces(&mem).remove(0)).0, ids)
    };
    let ((small, ids), (large, _), (both, _)) = (of(OF_2K), of(OF_16K), of(OF_16K_2K));
    let series = ids[1];
    assert_ne!(
        small[&(series, 1)],
        large[&(series, 1)],
        "a level above shows its size"
    );
    for (key, blocks) in &both {
        let like = if key.1 == 0 { &large } else { &small };
        assert_eq!(blocks, &like[key], "level {} of {:?}", key.1, key.0);
    }
}

#[test]
fn a_size_needs_a_track_and_fits_a_block() {
    let mem = MemPieces::new();
    let run = Run::create(&mem, Layout::UNALIGNED, SMALL);
    let none = TrackNum::new(900);
    let size = SummaryBlockBytes::all(Bytes::new(4096));
    assert!(matches!(
        run.mux.set_summary_block_bytes(none, size),
        Err(MuxError::Call(CallError::Kind { track })) if track == none
    ));
    let (numbers, _) = define(&run.mux, SMALL);
    let bytes = Bytes::new(ww_tape::MAX_BLOCK_LEN as u32 + 1);
    let fits = Bytes::new(4096);
    for (lowest, above) in [(bytes, fits), (fits, bytes)] {
        let refused = SummaryBlockBytes { lowest, above };
        assert!(matches!(
            run.mux.set_summary_block_bytes(numbers[0], refused),
            Err(MuxError::Call(CallError::SummaryBlock { bytes: b })) if b == bytes
        ));
    }
    run.close();
}
