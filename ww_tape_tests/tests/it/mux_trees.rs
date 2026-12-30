//! The summary trees of a piece written on after a stop: each item of it is in one node per level, wherever the writer
//! before stopped (MUX-2).

use std::collections::BTreeMap;

use ww_tape::index::IndexPolicy;
use ww_tape::{
    Block, BlockKind, ChainOptions, ItemNum, Layout, MemPieces, OwnerId, PieceTapes, SeriesGrid,
    SyncPolicy, TapeReader, TrackId, TrackNum, WriterOptions,
};
use ww_tape_mux::{
    Event, EventsHandle, EventsOptions, GridHandle, GridOptions, MuxOptions, TapeMux,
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
/// Steps the first writer writes.
const FIRST: u64 = 4;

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

/// Define the clock and both tracks on `mux`, the same way each time; their numbers and ids.
fn define(mux: &TapeMux<MemPieces>) -> ([TrackNum; 2], [TrackId; 2]) {
    let c = mux.define_clock(clock()).unwrap();
    let (e, s) = (events_track(1, c), series_track(c));
    let ids = [e.key.id(), s.key.id()];
    let numbers = [mux.define_track(e).unwrap(), mux.define_track(s).unwrap()];
    (numbers, ids)
}

impl Run {
    /// Both tracks on `mux`, on from the items `next` gives of each.
    fn on(mux: TapeMux<MemPieces>, next: impl Fn(TrackId) -> u64) -> Self {
        let (numbers, ids) = define(&mux);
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

    fn create(mem: &MemPieces, layout: Layout) -> Self {
        let mux = TapeMux::create(
            mem.clone(),
            OWNER,
            0,
            &[],
            options(layout),
            MuxOptions::default(),
        )
        .unwrap();
        Self::on(mux, |_| 0)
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

/// Resume the piece `torn`, write both tracks to the end of step `steps` and close, or stop
/// unclosed; the bytes of the piece.
fn go_on(torn: &[u8], steps: u64) -> (Vec<u8>, [TrackId; 2]) {
    let mem = plant(&[], torn);
    let options = options(Layout::UNALIGNED);
    let (mux, resumed) =
        TapeMux::resume(mem.clone(), OWNER, 0, options, MuxOptions::default()).unwrap();
    let done: Vec<Vec<u8>> = resumed.after_close.iter().map(|_| torn.to_vec()).collect();
    let mut run = Run::on(mux, |id| next_item(&done, &resumed.entries, id));
    run.write(steps);
    let ids = run.ids;
    run.close();
    (pieces(&mem).remove(0), ids)
}

/// A writer stopped inside the end of its piece, whose last summary blocks are partial, and going on with more items:
/// the trees that ended there are not grown over their last blocks. Stopped in the end of the piece again, too.
#[test]
fn a_piece_stopped_in_its_end_goes_on_in_trees_of_their_own() {
    let mem = MemPieces::new();
    let mut run = Run::create(&mem, Layout::UNALIGNED);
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
        let (twice, ids) = go_on(&piece[..at], FIRST + 1);
        check(&twice, ids, &what);
        let end = last_chunk(&twice);
        for at in cut_points(&twice, 0).into_iter().filter(|at| *at > end) {
            let (thrice, ids) = go_on(&twice[..at], FIRST + 2);
            check(&thrice, ids, &format!("{what}, then at {at}"));
            stops += 1;
        }
    }
    assert!(stops > 20, "{stops} stops");
}
