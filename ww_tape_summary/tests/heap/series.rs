//! The heap of series summaries as they are built: nodes merge in place, a copy only to change a node's scale.

use exact_units::Magnitude;
use ww_tape::{
    Element, ElementDesc, ItemNum, Ratio64, SampleShape, SeriesGrid, TileCoords, TrackId, TrackNum,
};
use ww_tape_summary::{
    ChannelStats, SeriesNode, SeriesStart, SeriesStats, SeriesSummaries, SeriesSummarySpec, Value,
};
use ww_tape_testalloc::thread_heap_of;

/// A node of `channels` complex i16 channels at `scale`, each of one sample `v`.
fn node(channels: usize, scale: Magnitude, v: i64) -> SeriesNode {
    let mut c = ChannelStats::empty(ElementDesc::of(Element::ComplexI16));
    c.min = [Value::I64(v); 2];
    c.max = [Value::I64(v); 2];
    c.sum = [v as f64; 2];
    SeriesNode {
        scale,
        channels: vec![c; channels],
        bits: Vec::new(),
    }
}

/// Allocations `f` makes on this thread.
fn allocations_of<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let (out, heap) = thread_heap_of(f);
    (out, heap.allocations)
}

/// Two nodes at one scale merge with no allocation, whatever their channels.
#[test]
fn nodes_at_one_scale_merge_in_place() {
    for channels in [1, 4] {
        let mut a = node(channels, Magnitude::ONE, 3);
        let b = node(channels, Magnitude::ONE, -7);
        let ((), n) = allocations_of(|| a.merge(&b, 10, 20).unwrap());
        assert_eq!(n, 0, "{channels} channels at one scale: {n} allocations");
        assert_eq!(a.channels[0].min, [Value::I64(-7); 2]);
        assert_eq!(a.channels[0].max, [Value::I64(3); 2]);
    }
}

/// A node at a coarser scale is copied once to change its scale; the finer one merges into it as it is.
#[test]
fn nodes_at_two_scales_copy_only_to_rescale() {
    let milli = Magnitude::pow10(-3);
    let micro = Magnitude::pow10(-6);
    let mut a = node(2, milli, 3);
    let b = node(2, micro, -7);
    let ((), n) = allocations_of(|| a.merge(&b, 10, 20).unwrap());
    assert!(n <= 1, "the coarser node first: {n} allocations");
    assert_eq!(a.scale, micro);
    assert_eq!(a.channels[0].min, [Value::I64(-7); 2]);
    assert_eq!(a.channels[0].max, [Value::I64(3000); 2]);

    let mut a = node(2, micro, 3);
    let b = node(2, milli, -7);
    let ((), n) = allocations_of(|| a.merge(&b, 10, 20).unwrap());
    assert!(n <= 1, "the coarser node second: {n} allocations");
    assert_eq!(a.channels[0].min, [Value::I64(-7000); 2]);
}

/// A failed merge leaves the node as it was, whichever node can't take the finer scale. Compared as text: the
/// maximum power of no power stored is NaN.
#[test]
fn a_merge_past_the_scale_leaves_the_node() {
    let big = node(1, Magnitude::pow10(-3), i64::MAX / 10);
    let small = node(1, Magnitude::pow10(-6), 1);
    let mut a = big.clone();
    assert!(a.merge(&small, 1, 1).is_err());
    assert_eq!(format!("{a:?}"), format!("{big:?}"));
    let mut b = small.clone();
    assert!(b.merge(&big, 1, 1).is_err());
    assert_eq!(format!("{b:?}"), format!("{small:?}"));
}

/// Frames of a chunk: 1 MiB of complex i16.
const CHUNK_FRAMES: usize = 1 << 18;
/// Frames of a push.
const PUSH_FRAMES: usize = 1 << 14;
/// Samples of a level-0 node, log2.
const BASE_SHIFT: u8 = 10;

/// The allocations a 1 MiB chunk of one complex i16 channel takes through [SeriesSummaries], its blocks taken after
/// each push: the second chunk, so levels and buffers the first one opened are counted once.
fn chunk_allocations() -> u64 {
    let shape = SampleShape::new(ElementDesc::of(Element::ComplexI16), 1);
    let start = SeriesStart {
        track_id: TrackId::new(1),
        track_number: TrackNum::new(1),
        shape,
        first_item: ItemNum::new(0),
        grid: SeriesGrid::start(0, 0, Magnitude::ONE),
        period: Ratio64::ONE,
        tile: TileCoords::NONE,
        tile_cells: 1,
    };
    let spec = SeriesSummarySpec {
        base_shift: BASE_SHIFT,
        stats: SeriesStats::all(ElementDesc::of(Element::ComplexI16)),
        clip: None,
    };
    let mut s = SeriesSummaries::<i16>::new(start, spec).unwrap();
    let push: Vec<i16> = (0..PUSH_FRAMES * 2)
        .map(|i| (i.wrapping_mul(7919) % 65_521) as i16)
        .collect();
    let chunk = |s: &mut SeriesSummaries<i16>| {
        for _ in 0..CHUNK_FRAMES / PUSH_FRAMES {
            s.push(&push, 0).unwrap();
            drop(s.take_blocks());
        }
    };
    chunk(&mut s);
    let ((), n) = allocations_of(|| chunk(&mut s));
    n
}

/// Allocations of a 1 MiB chunk of series summaries: 256 level-0 nodes, 16 above them, one above those. Each node
/// at one scale merges into its parent in place, and only a parent's first child is copied to start it.
#[test]
fn a_chunk_of_series_summaries_merges_nodes_in_place() {
    let n = chunk_allocations();
    let want = 450;
    assert!(
        n <= want,
        "a 1 MiB chunk: {n} allocations, want at most {want}"
    );
}
