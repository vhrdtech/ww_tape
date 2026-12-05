//! A series of bits through a [TapeMux]: its handle keeps bit summaries per piece, every node is what the samples
//! give, and a mux resumed after a crash rebuilds them to the bytes of the run without the crash (SUM-5).

use exact_units::Magnitude;
use shrink_wrap::prelude::*;
use ww_tape::chunk::{ChunkHead, ColumnKind, ColumnSpec};
use ww_tape::samples::{encode, max_encoded_len};
use ww_tape::{
    BlockKind, ClockNum, Codec, EndMode, GridDef, ItemNum, Items, MemPieces, OwnerId, Ratio64,
    SeriesGrid, TapeReader, TileCoords, TrackKind, TrackNum, TrackRepeat, TrackSpec, track_key,
};
use ww_tape_mux::{GridOptions, Leaves, MuxOptions, TapeMux};
use ww_tape_summary::{BitState, BitStats, SeriesStats, SeriesSummarySpec, Summary, Tree};

use crate::mux_handles::{clock, options};
use crate::mux_multi::{next_item, pieces, plant};
use crate::resume::cut_points;

const OWNER: OwnerId = OwnerId([0x5b; 32]);
const CHANNELS: usize = 3;

/// Three flags a sample per 1000 ticks, with bit summaries of 64 samples a level-0 node.
fn flags_track(clock: ClockNum) -> TrackSpec<'static> {
    let mut def = GridDef::of::<bool>(CHANNELS as u32, Ratio64::int(1000).unwrap());
    def.summaries = Some(SeriesSummarySpec {
        base_shift: 6,
        stats: SeriesStats::default(),
        clip: None,
    });
    TrackSpec {
        key: track_key(0x5b, &[ww_tape::Segment::Name("flags")]),
        clock,
        dimensions: RefVec::Slice { slice: &[] },
        items: Items::numbers::<bool>(None),
        label: "flags",
        repeat: TrackRepeat::Stream,
        kind: TrackKind::Series(def),
        relations: RefVec::Slice { slice: &[] },
        owner: [0; 32],
        defined_twice: false,
    }
}

/// Sample `i`: a flag that changes every ~100 samples, one that is mostly true with short drops, and noise.
fn sample(i: u64) -> [bool; CHANNELS] {
    let noise = (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 61) == 0;
    [(i / 97 + i / 131) % 2 == 1, i % 1000 >= 40, noise]
}

/// The bits of channel `ch` over samples `[from, from + items)`, counted from the samples.
fn model(ch: usize, from: u64, items: u64) -> BitStats {
    let xs: Vec<bool> = (from..from + items).map(|i| sample(i)[ch]).collect();
    let mut s = BitStats {
        first: xs[0],
        last: xs[xs.len() - 1],
        ones: xs.iter().filter(|x| **x).count() as u64,
        ..BitStats::default()
    };
    for k in 1..xs.len() {
        if xs[k] != xs[k - 1] {
            s.transitions += 1;
            if s.first_edge == 0 {
                s.first_edge = k as u64;
            }
            s.last_edge = k as u64;
        }
    }
    s
}

/// Write samples `from..samples` of [flags_track] in chunks of `chunk` samples, pushed in uneven batches, and close.
fn write(mux: TapeMux<MemPieces>, from: u64, samples: u64, chunk: u32) {
    let c = mux.define_clock(clock()).unwrap();
    let track = mux.define_track(flags_track(c)).unwrap();
    let mut h = mux
        .grid::<bool>(
            track,
            GridOptions {
                chunk_steps: chunk,
                latency: None,
                first_item: ItemNum::new(from),
                first_tick: from as i64 * 1000,
                ..GridOptions::default()
            },
        )
        .unwrap();
    h.regrid(SeriesGrid::start(0, 0, Magnitude::ONE)).unwrap();
    let (mut at, mut k) = (from, 0u64);
    while at < samples {
        let n = (1 + (k * 1_337) % 2_500).min(samples - at);
        let xs: Vec<bool> = (at..at + n).flat_map(sample).collect();
        h.push(&xs).unwrap();
        at += n;
        k += 1;
    }
    h.finish().unwrap();
    mux.close().unwrap();
}

/// A handle of a series of bits writes bit summary blocks in each piece: its level-0 nodes cover the piece's chunks,
/// and every node of every level holds the bits of its samples.
#[test]
fn a_series_of_bits_keeps_bit_summaries_per_piece() {
    const SAMPLES: u64 = 120_000;
    let mem = MemPieces::new();
    let mux = TapeMux::create(
        mem.clone(),
        OWNER,
        0,
        &[],
        options(8),
        MuxOptions::default(),
    )
    .unwrap();
    write(mux, 0, SAMPLES, 4096);
    let id = flags_track(ClockNum::new(1)).key.id();
    let pieces = pieces(&mem);
    assert!(pieces.len() > 2, "the chain is cut");
    let mut buf = Vec::new();
    let (mut nodes, mut states) = (0, [0usize; 3]);
    for (p, bytes) in pieces.iter().enumerate() {
        let r = TapeReader::open(&bytes[..]).unwrap();
        let entries = r.track_entries(0, id).unwrap();
        let in_chunks: u64 = entries
            .iter()
            .filter(|e| e.kind == BlockKind::Series)
            .map(|e| e.count)
            .sum();
        let mut in_nodes = 0;
        for e in entries.iter().filter(|e| e.kind == BlockKind::Summary) {
            // the index names the tree by its byte: 3 bits
            assert_eq!(e.tree, 3, "a bits tree in the index");
            let b = r.read_block(0, e, &mut buf).unwrap();
            let s = Summary::of_block(&b).unwrap();
            let h = s.head();
            assert_eq!(h.tree, Tree::Bits);
            for i in 0..s.node_count() {
                let (from, items) = h.node_items(i as u64).unwrap();
                for ch in 0..CHANNELS {
                    let got = s.bit_stats(ch as u16, i).unwrap();
                    assert_eq!(
                        got,
                        model(ch, from, items),
                        "piece {p} L{} items {from}+{items}",
                        h.level
                    );
                    states[match got.state() {
                        BitState::Low => 0,
                        BitState::High => 1,
                        BitState::Mixed => 2,
                    }] += 1;
                }
                nodes += 1;
            }
            if h.level == 0 {
                in_nodes += h.items;
            }
        }
        assert_eq!(
            in_nodes, in_chunks,
            "piece {p}: its level-0 nodes cover its chunks"
        );
    }
    assert!(nodes > 2000, "{nodes} nodes");
    let [low, high, mixed] = states;
    assert!(
        low > 0 && high > 0 && mixed > 0,
        "nodes of every state: {states:?}"
    );
}

/// Crash a run of a series of bits at every block boundary and bytes between: a resumed mux, given the samples
/// after the last chunk kept, rebuilds the bit summaries of the torn piece and writes the bytes of the whole run.
#[test]
fn a_mux_of_bits_crashed_anywhere_resumes_to_the_bytes_of_the_whole_run() {
    const SAMPLES: u64 = 40_000;
    let whole = MemPieces::new();
    let mux = TapeMux::create(
        whole.clone(),
        OWNER,
        0,
        &[],
        options(24),
        MuxOptions::default(),
    )
    .unwrap();
    write(mux, 0, SAMPLES, 1024);
    let want = pieces(&whole);
    assert_eq!(want.len(), 2, "a piece ended by a cut and the last");
    let id = flags_track(ClockNum::new(1)).key.id();
    let mut crashes = 0;
    for (p, piece) in want.iter().enumerate() {
        let (done, _) = want.split_at(p);
        for at in cut_points(piece, 20) {
            if p + 1 == want.len() && at == piece.len() {
                continue;
            }
            let mem = plant(done, &piece[..at]);
            let (mux, resumed) =
                TapeMux::resume(mem.clone(), OWNER, 0, options(24), MuxOptions::default()).unwrap();
            let from = next_item(done, &resumed.entries, id);
            write(mux, from, SAMPLES, 1024);
            assert!(
                pieces(&mem) == want,
                "a crash in piece {p} at {at} of {}",
                piece.len()
            );
            crashes += 1;
        }
    }
    assert!(crashes > 30, "{crashes} crashes");
}

/// The run of [write] through a summarized sender instead of a handle: chunks of `chunk` samples it encoded itself,
/// each with the sample leaves the sender gives for bits.
fn write_by_sender(mux: TapeMux<MemPieces>, samples: u64, chunk: u64) {
    let c = mux.define_clock(clock()).unwrap();
    let spec = flags_track(c);
    let id = spec.key.id();
    let shape = spec
        .clone()
        .numbered(TrackNum::new(1))
        .series_shape()
        .unwrap();
    let track = mux.define_track(spec).unwrap();
    let period = Ratio64::int(1000).unwrap();
    let grid = SeriesGrid::start(0, 0, Magnitude::ONE);
    let s = mux.summarized_chunks(track).unwrap();
    for k in 0..samples / chunk {
        let first = ItemNum::new(k * chunk);
        let values: Vec<bool> = (k * chunk..(k + 1) * chunk).flat_map(sample).collect();
        let mut bytes = vec![0; max_encoded_len(Codec::RAW, shape, values.len()).unwrap()];
        let len = encode(Codec::RAW, shape, &values, &mut bytes).unwrap();
        bytes.truncate(len);
        let (first_tick, last_tick) = grid.chunk_ticks(period, first, chunk as u32).unwrap();
        let head = ChunkHead {
            kind: BlockKind::Series,
            track_id: id,
            track_number: track,
            first_item: first,
            count: chunk as u32,
            first_tick,
            last_tick,
            latest_end: last_tick,
            time_mode: 0,
            end_mode: EndMode::Absent,
            grid: Some(grid),
            tile: TileCoords::NONE,
            level: 0,
        };
        let column = ColumnSpec {
            kind: ColumnKind::Samples,
            codec: Codec::RAW,
            param: 0,
            len: bytes.len(),
        };
        let mut leaves = s.sample_leaves::<bool>(first, grid).unwrap().unwrap();
        leaves.push(&values, 0).unwrap();
        let leaves = Leaves::series(leaves).unwrap();
        s.send_placed(head, vec![(column, bytes)], Some(leaves))
            .unwrap()
            .unwrap();
    }
    s.flush().unwrap();
    drop(s);
    mux.close().unwrap();
}

/// A sender's sample leaves of bits give the bytes of a handle of the same series, bit summaries included.
#[test]
fn a_senders_bit_leaves_give_the_bytes_of_a_handle() {
    const SAMPLES: u64 = 16 * 1024;
    let run = |sender: bool| {
        let mem = MemPieces::new();
        let mux = TapeMux::create(
            mem.clone(),
            OWNER,
            0,
            &[],
            options(6),
            MuxOptions::default(),
        )
        .unwrap();
        if sender {
            write_by_sender(mux, SAMPLES, 1024);
        } else {
            write(mux, 0, SAMPLES, 1024);
        }
        pieces(&mem)
    };
    let handle = run(false);
    assert!(handle.len() > 1, "the chain is cut");
    assert!(run(true) == handle, "the sender's series is the handle's");
}
