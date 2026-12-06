use std::fmt::Write as _;
use std::{collections::BTreeMap, ops::Range};
use ww_tape::ClockNum;
use ww_tape::ItemNum;
use ww_tape::{TrackId, TrackNum};

use super::*;
use ww_tape::{
    Block, BlockError, BoundError, Element, ElementDesc, Magnitude, Ratio64, SampleShape,
    SeriesError, SeriesGrid,
};

/// The description of a predefined element.
fn ed(e: Element) -> ElementDesc {
    ElementDesc::of(e)
}

/// `bytes` appended to `out` as lowercase hex, two digits per byte: the shape a golden file's byte dump is built in.
pub(crate) fn push_hex(out: &mut String, bytes: &[u8]) {
    for byte in bytes {
        write!(out, "{byte:02x}").unwrap();
    }
}

/// xorshift64*: workloads without a dependency.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// An event workload: starts, ends, flags.
pub(crate) type Items = Vec<(i64, i64, u32)>;

/// A named event workload and the fields its tree keeps.
type Workload = (&'static str, fn(usize, &mut Rng) -> Items, EventFields);

fn bursty(n: usize, rng: &mut Rng) -> Items {
    let mut t = 0i64;
    (0..n)
        .map(|_| {
            t += if rng.below(16) == 0 {
                rng.below(1_000_000) as i64
            } else {
                rng.below(200) as i64
            };
            (t, t, 0)
        })
        .collect()
}

fn periodic_jitter(n: usize, rng: &mut Rng) -> Items {
    (0..n as i64)
        .map(|i| {
            let t = i * 1_000_000 + rng.below(600) as i64;
            (
                t,
                t,
                if rng.below(1000) == 0 {
                    1 << rng.below(32)
                } else {
                    0
                },
            )
        })
        .collect()
}

fn exact_gaps(n: usize, rng: &mut Rng) -> Items {
    let mut t = 0i64;
    (0..n)
        .map(|_| {
            t += if rng.below(5000) == 0 {
                7_000_000_000
            } else {
                1_000_000
            };
            (t, t, 0)
        })
        .collect()
}

fn sparse(n: usize, rng: &mut Rng) -> Items {
    let mut t = -50_000_000_000i64;
    (0..n)
        .map(|_| {
            t += rng.below(40_000_000_000) as i64;
            (t, t, rng.below(4) as u32)
        })
        .collect()
}

/// Spans of mixed lengths: some long ones reach over many later items.
pub(crate) fn spans(n: usize, rng: &mut Rng) -> Items {
    let mut t = 0i64;
    (0..n)
        .map(|_| {
            t += rng.below(1000) as i64;
            let d = if rng.below(500) == 0 {
                rng.below(100_000_000) as i64
            } else {
                rng.below(800) as i64
            };
            (t, t + d, rng.below(2) as u32 * 4)
        })
        .collect()
}

/// Every node of every level read back from `blocks`: (level, node) to (first item, items, node).
fn event_levels(blocks: &[Vec<u8>]) -> BTreeMap<(u8, u64), (u64, u64, EventNode)> {
    let mut m = BTreeMap::new();
    for b in blocks {
        let block = Block::read(b).expect("a good block");
        assert_eq!(block.kind, ww_tape::BlockKind::Summary);
        let s = Summary::of_block(&block).expect("a summary");
        let h = s.head();
        for i in 0..s.node_count() {
            let (first, items) = h.node_items(i as u64).unwrap();
            let old = m.insert(
                (h.level, h.first_node() + i as u64),
                (first, items, s.event_node(i).unwrap()),
            );
            assert!(old.is_none(), "node written twice");
        }
    }
    m
}

/// The node of `items[from..to]` computed directly.
fn naive_event(items: &[(i64, i64, u32)], fields: EventFields) -> EventNode {
    EventNode {
        first_tick: items[0].0,
        last_tick: items[items.len() - 1].0,
        flags: if fields.flags {
            items.iter().fold(0, |f, x| f | x.2)
        } else {
            0
        },
        latest_end: items.iter().map(|x| x.1).max().unwrap(),
    }
}

/// Build the tree of `items` (item numbers from `origin`), check every level against the naive model and that each
/// parent is its children merged; returns the blocks.
fn check_events(items: &Items, origin: u64, fields: EventFields, runs: bool) -> Vec<Vec<u8>> {
    let mut tree = EventTree::new(
        TrackId::new(0x1234),
        TrackNum::new(3),
        fields,
        ItemNum::new(origin),
    );
    if runs {
        // the same items as runs that stop at level-0 node edges and every 128 items
        let mut i = 0usize;
        while i < items.len() {
            let item = origin + i as u64;
            let to_node = 2048 - (item % 2048);
            let n = (to_node.min(128 - item % 128) as usize).min(items.len() - i);
            let run = &items[i..i + n];
            tree.push_run(ItemRun {
                count: n as u64,
                first_tick: run[0].0,
                last_tick: run[n - 1].0,
                flags: run.iter().fold(0, |f, x| f | x.2),
                latest_end: run.iter().map(|x| x.1).max().unwrap(),
            })
            .unwrap();
            i += n;
        }
    } else {
        for &(s, e, f) in items {
            tree.push(s, e, f).unwrap();
        }
    }
    let mut blocks = tree.take_blocks();
    tree.finish().unwrap();
    blocks.extend(tree.take_blocks());
    let got = event_levels(&blocks);
    let end = origin + items.len() as u64;
    let top = got.keys().map(|k| k.0).max().unwrap();
    for level in 0..=top {
        let shift = EVENT_BASE_SHIFT + FANOUT_SHIFT * level;
        let first = origin >> shift;
        let last = (end - 1) >> shift;
        let nodes = last - first + 1;
        assert_eq!(
            nodes == 1,
            level == top,
            "the top level, only it, has a single node"
        );
        for n in first..=last {
            let (fi, count, node) = got[&(level, n)];
            let from = (n << shift).max(origin);
            let to = ((n + 1) << shift).min(end);
            assert_eq!(
                (fi, count),
                (from, to - from),
                "level {level} node {n} items"
            );
            let slice = &items[(from - origin) as usize..(to - origin) as usize];
            assert_eq!(node, naive_event(slice, fields), "level {level} node {n}");
            if level > 0 {
                // a reader merging the children in order gets the parent
                let mut kids = (n << FANOUT_SHIFT..(n + 1) << FANOUT_SHIFT)
                    .filter_map(|c| got.get(&(level - 1, c)));
                let mut m = kids.next().unwrap().2;
                for k in kids {
                    m.merge(&k.2);
                }
                assert_eq!(m, node);
            }
        }
    }
    assert_eq!(got.keys().filter(|k| k.0 > top).count(), 0);
    blocks
}

#[test]
fn event_tree_matches_naive_model() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let instants = EventFields {
        flags: true,
        latest_end: false,
    };
    let span_fields = EventFields {
        flags: true,
        latest_end: true,
    };
    let workloads: [Workload; 5] = [
        ("bursty", bursty, EventFields::default()),
        ("periodic-jitter", periodic_jitter, instants),
        ("exact-gaps", exact_gaps, instants),
        ("sparse", sparse, instants),
        ("spans", spans, span_fields),
    ];
    for (name, make, fields) in workloads {
        for (n, origin) in [
            (1, 0),
            (2047, 0),
            (2048, 0),
            (2049, 0),
            (40_000, 0),
            (40_000, 2048 * 15 + 100),
            (600_000, 0),
            (600_000, 524_288 - 3),
        ] {
            let items = make(n, &mut rng);
            let a = check_events(&items, origin, fields, false);
            let b = check_events(&items, origin, fields, true);
            assert_eq!(a, b, "{name}: runs and single items give the same bytes");
        }
    }
}

#[test]
fn event_tree_refuses_bad_input() {
    let f = EventFields {
        flags: false,
        latest_end: false,
    };
    let mut t = EventTree::new(TrackId::new(1), TrackNum::new(1), f, ItemNum::new(0));
    t.push(10, 10, 0).unwrap();
    assert!(t.push(9, 9, 0).is_err(), "out of order");
    assert!(t.push(11, 12, 0).is_err(), "a span in a tree of instants");
    let run = |count| ItemRun {
        count,
        first_tick: 20,
        last_tick: 30,
        flags: 0,
        latest_end: 30,
    };
    assert!(t.push_run(run(0)).is_err());
    assert!(t.push_run(run(2048)).is_err(), "across a level-0 node");
    t.push_run(run(2047)).unwrap();
    assert!(
        t.take_blocks().is_empty(),
        "node 0 closed, its batch not full yet"
    );
}

/// Overview of 1 G items: the level of 32768 items is about 30 000 nodes, about 600 KB, enough for 2000 pixels.
#[test]
fn overview_of_a_billion_items_reads_a_level() {
    let n: u64 = 1_000_000_000;
    let fields = EventFields {
        flags: true,
        latest_end: false,
    };
    let mut tree = EventTree::new(TrackId::new(9), TrackNum::new(1), fields, ItemNum::new(0));
    let mut item = 0u64;
    let mut bytes = BTreeMap::<u8, (usize, u64)>::new();
    let mut tally = |blocks: Vec<Vec<u8>>| {
        for b in blocks {
            let h = Summary::read(&b).unwrap().head();
            let e = bytes.entry(h.level).or_default();
            e.0 += b.len();
            e.1 += h.node_count();
        }
    };
    while item < n {
        let count = (n - item).min(2048);
        let t = (item * 1000) as i64;
        tree.push_run(ItemRun {
            count,
            first_tick: t,
            last_tick: t + (count as i64 - 1) * 1000,
            flags: 0,
            latest_end: t + (count as i64 - 1) * 1000,
        })
        .unwrap();
        item += count;
        if item.is_multiple_of(1 << 24) {
            tally(tree.take_blocks());
        }
    }
    tree.finish().unwrap();
    tally(tree.take_blocks());
    let (level1, nodes1) = bytes[&1];
    assert_eq!(nodes1, n.div_ceil(32_768));
    assert!(level1 < 650_000, "level 1 is {level1} bytes");
    assert!(nodes1 / 2000 >= 15, "about 15 nodes per pixel");
    let (level2, _) = bytes[&2];
    assert!(level2 < 40_000, "level 2 is {level2} bytes");
    assert_eq!(
        bytes.keys().max(),
        Some(&5),
        "levels 0 to 5, one node on top"
    );
    assert_eq!(bytes[&5].1, 1);
}

/// A series of interleaved frames: `channels × components` scalars per sample.
fn series_blocks<T: Scalar>(
    data: &[T],
    shape: SampleShape,
    spec: SeriesSummarySpec,
    first_item: u64,
    flags: &dyn Fn(usize) -> u32,
    pushes: usize,
) -> Vec<Vec<u8>> {
    let start = SeriesStart {
        track_id: TrackId::new(77),
        track_number: TrackNum::new(2),
        shape,
        first_item: ItemNum::new(first_item),
        grid: SeriesGrid::start(first_item, 1000, Magnitude::ONE),
        period: Ratio64::new(62_500, 3).unwrap(),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let mut s = SeriesSummaries::<T>::new(start, spec).unwrap();
    let stride = shape.lanes().unwrap() as usize;
    let frames = data.len() / stride;
    // pushes of uneven sizes, flags per push
    let mut at = 0usize;
    let mut k = 0usize;
    let mut blocks = vec![];
    while at < frames {
        let n = ((frames / pushes.max(1)) + k % 7).max(1).min(frames - at);
        s.push(&data[at * stride..(at + n) * stride], flags(k))
            .unwrap();
        at += n;
        k += 1;
        blocks.extend(s.take_blocks());
    }
    s.finish().unwrap();
    blocks.extend(s.take_blocks());
    blocks
}

/// Every node of every channel read back: (level, node, channel) to (first item, items, stats).
fn series_levels(blocks: &[Vec<u8>]) -> BTreeMap<(u8, u64, u16), (u64, u64, ChannelStats)> {
    let mut m = BTreeMap::new();
    for b in blocks {
        let s = Summary::of_block(&Block::read(b).unwrap()).unwrap();
        let h = s.head();
        let Layout::Series { channels, .. } = h.layout else {
            panic!("a series block")
        };
        for i in 0..s.node_count() {
            let (first, items) = h.node_items(i as u64).unwrap();
            for ch in 0..channels {
                let old = m.insert(
                    (h.level, h.first_node() + i as u64, ch),
                    (first, items, s.channel_stats(ch, i).unwrap()),
                );
                assert!(old.is_none(), "node written twice");
            }
        }
    }
    m
}

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a.is_nan() && b.is_nan()) || a == b || (a - b).abs() <= rel * a.abs().max(b.abs())
}

/// The 64 bits of a minimum or maximum, as an 8-byte column would hold them.
pub(crate) fn value_bits(v: Value) -> u64 {
    match v {
        Value::I64(v) => v.cast_unsigned(),
        Value::U64(v) => v,
        Value::F64(v) => v.to_bits(),
    }
}

fn same_bits(a: &ChannelStats, b: &ChannelStats) -> bool {
    a.min.map(value_bits) == b.min.map(value_bits)
        && a.max.map(value_bits) == b.max.map(value_bits)
        && a.sum.map(f64::to_bits) == b.sum.map(f64::to_bits)
        && a.sum_sq.map(f64::to_bits) == b.sum_sq.map(f64::to_bits)
        && a.clipped == b.clipped
        && a.flags == b.flags
        && a.power_mean.to_bits() == b.power_mean.to_bits()
        && a.power_max.to_bits() == b.power_max.to_bits()
}

/// The samples a series check models, with the flags of every frame as the builder saw them.
struct SeriesModel<'a, T> {
    data: &'a [T],
    stride: usize,
    comps: usize,
    stats: SeriesStats,
    clip: (T, T),
    sum_rel: f64,
    frame_flags: Vec<u32>,
}

impl<T: Scalar> SeriesModel<'_, T> {
    fn val(&self, f: usize, ch: usize, c: usize) -> T {
        self.data[f * self.stride + ch * self.comps + c]
    }

    /// Check the statistics of channel `ch` over frames `fr` against the samples.
    fn check(&self, s: &ChannelStats, ch: usize, fr: &Range<usize>, tag: &str) {
        for c in 0..self.comps {
            self.check_component(s, ch, c, fr, tag);
        }
        if self.stats.clipped {
            let want = fr
                .clone()
                .filter(|&f| {
                    (0..self.comps).any(|c| {
                        let x = self.val(f, ch, c);
                        !(self.clip.0 < x && x < self.clip.1)
                    })
                })
                .count() as u64;
            assert_eq!(s.clipped, want, "clipped {tag}");
        }
        if self.stats.flags {
            assert_eq!(
                s.flags,
                self.frame_flags[fr.clone()].iter().fold(0, |a, b| a | b)
            );
        }
        if self.stats.power_mean || self.stats.power_max {
            self.check_power(s, ch, fr, tag);
        }
    }

    fn check_component(&self, s: &ChannelStats, ch: usize, c: usize, fr: &Range<usize>, tag: &str) {
        let xs: Vec<T> = fr
            .clone()
            .map(|f| self.val(f, ch, c))
            .filter(|x| x.partial_cmp(x).is_some())
            .collect();
        if self.stats.min {
            let min = xs.iter().copied().reduce(|a, b| if b < a { b } else { a });
            check_extreme(s.min[c], min, &format!("min {tag}"));
        }
        if self.stats.max {
            let max = xs.iter().copied().reduce(|a, b| if b > a { b } else { a });
            check_extreme(s.max[c], max, &format!("max {tag}"));
        }
        let sum: f64 = fr.clone().map(|f| self.val(f, ch, c).to_f64()).sum();
        let sq: f64 = fr
            .clone()
            .map(|f| self.val(f, ch, c).to_f64().powi(2))
            .sum();
        if self.stats.sum {
            assert!(
                close(s.sum[c], sum, self.sum_rel),
                "sum {tag}: {} {sum}",
                s.sum[c]
            );
        }
        if self.stats.sum_sq {
            assert!(close(s.sum_sq[c], sq, self.sum_rel), "sum_sq {tag}");
        }
    }

    fn check_power(&self, s: &ChannelStats, ch: usize, fr: &Range<usize>, tag: &str) {
        let p: Vec<f64> = fr
            .clone()
            .map(|f| self.val(f, ch, 0).to_f64().powi(2) + self.val(f, ch, 1).to_f64().powi(2))
            .collect();
        let mean = p.iter().sum::<f64>() / p.len() as f64;
        let pmax = p.iter().copied().fold(f64::NAN, f64::max);
        if self.stats.power_mean {
            assert!(
                close(f64::from(s.power_mean), mean, 1e-6),
                "power mean {tag}"
            );
        }
        if self.stats.power_max {
            assert_eq!(s.power_max, pmax as f32, "power max {tag}");
        }
    }
}

/// A minimum or maximum read back equals the model's bit for bit; NaN where every sample is NaN.
fn check_extreme<T: Scalar>(got: Value, want: Option<T>, tag: &str) {
    match want {
        Some(m) => assert_eq!(value_bits(got), value_bits(m.value()), "{tag}"),
        None => assert!(got.as_f64().is_nan(), "{tag}"),
    }
}

/// The flags of every frame: a frame's flags are those of the push it came in.
fn push_flags(frames: usize, pushes: usize, flags: &dyn Fn(usize) -> u32) -> Vec<u32> {
    let mut frame_flags = vec![0u32; frames];
    let mut at = 0usize;
    let mut k = 0usize;
    while at < frames {
        let n = ((frames / pushes.max(1)) + k % 7).max(1).min(frames - at);
        frame_flags[at..at + n].fill(flags(k));
        at += n;
        k += 1;
    }
    frame_flags
}

/// Nodes read back by [series_levels].
type Levels = BTreeMap<(u8, u64, u16), (u64, u64, ChannelStats)>;

/// Check that channel `ch` of node `n` at `level` equals its children merged in order.
fn check_children_merged(
    got: &Levels,
    level: u8,
    n: u64,
    ch: usize,
    element: ElementDesc,
    s: &ChannelStats,
) {
    let mut m = ChannelStats::empty(element);
    let mut items = 0;
    for c in n << FANOUT_SHIFT..(n + 1) << FANOUT_SHIFT {
        if let Some(k) = got.get(&(level - 1, c, ch as u16)) {
            m.merge(&k.2, items, k.1);
            items += k.1;
        }
    }
    assert!(
        same_bits(&m, s),
        "L{level} n{n}: children merged {m:?} vs {s:?}"
    );
}

/// Check every level of a series against statistics computed straight from the samples, and every parent against
/// its children merged in order.
#[expect(
    clippy::too_many_arguments,
    reason = "a test helper over every series parameter"
)]
fn check_series<T: Scalar>(
    data: &[T],
    shape: SampleShape,
    spec: SeriesSummarySpec,
    first_item: u64,
    flags: &dyn Fn(usize) -> u32,
    pushes: usize,
    clip: (T, T),
    exact_sums: bool,
) {
    let blocks = series_blocks(data, shape, spec, first_item, flags, pushes);
    let got = series_levels(&blocks);
    let element = shape.element;
    let comps = usize::from(components(element));
    let channels = shape.channels as usize;
    let stride = channels * comps;
    let frames = data.len() / stride;
    let end = first_item + frames as u64;
    let top = got.keys().map(|k| k.0).max().unwrap();
    let model = SeriesModel {
        data,
        stride,
        comps,
        stats: spec.stats,
        clip,
        sum_rel: if exact_sums { 0.0 } else { 1e-9 },
        frame_flags: push_flags(frames, pushes, flags),
    };
    for level in 0..=top {
        let shift = spec.base_shift + FANOUT_SHIFT * level;
        let (first, last) = (first_item >> shift, (end - 1) >> shift);
        assert_eq!(
            first == last,
            level == top,
            "the top level, only it, has a single node"
        );
        for n in first..=last {
            let from = (n << shift).max(first_item);
            let to = ((n + 1) << shift).min(end);
            let fr = (from - first_item) as usize..(to - first_item) as usize;
            for ch in 0..channels {
                let (fi, count, s) = got[&(level, n, ch as u16)];
                assert_eq!((fi, count), (from, to - from));
                model.check(&s, ch, &fr, &format!("L{level} n{n}"));
                if level > 0 {
                    check_children_merged(&got, level, n, ch, element, &s);
                }
            }
        }
    }
}

fn spec(base_shift: u8, stats: SeriesStats, clip: Option<ClipRange>) -> SeriesSummarySpec {
    SeriesSummarySpec {
        base_shift,
        stats,
        clip,
    }
}

#[test]
fn series_summaries_match_naive_model() {
    let mut rng = Rng(42);
    let no_flags = |_k: usize| 0u32;
    let some_flags = |k: usize| {
        if k.is_multiple_of(5) {
            1 << (k % 32)
        } else {
            0
        }
    };

    // complex i16 IQ, 2 channels, full scale clipping, every statistic
    let shape = SampleShape::new(ed(Element::ComplexI16), 2);
    let iq: Vec<i16> = (0..200_000 * 4)
        .map(|i| {
            if i % 9973 == 0 {
                i16::MAX
            } else {
                (rng.next() >> 48) as i16 / 4
            }
        })
        .collect();
    for first in [0, 1000, 65_536 * 3 - 17] {
        check_series(
            &iq,
            shape,
            spec(6, SeriesStats::all(shape.element), None),
            first,
            &some_flags,
            37,
            (i16::MIN, i16::MAX),
            true,
        );
    }

    // f32 with NaN and infinities, one channel
    let shape = SampleShape::scalar(ed(Element::F32));
    let f: Vec<f32> = (0..300_000)
        .map(|i| match i % 10_007 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            _ => (rng.next() >> 40) as f32 / 1000.0 - 8000.0,
        })
        .collect();
    check_series(
        &f,
        shape,
        spec(10, SeriesStats::all(shape.element), None),
        0,
        &no_flags,
        3,
        (f32::NEG_INFINITY, f32::INFINITY),
        false,
    );

    // a node of only NaN
    let nan = vec![f64::NAN; 100];
    check_series(
        &nan,
        SampleShape::scalar(ed(Element::F64)),
        spec(4, SeriesStats::all(ed(Element::F64)), None),
        0,
        &no_flags,
        1,
        (f64::NEG_INFINITY, f64::INFINITY),
        false,
    );

    // u8 with a declared clip range and only some statistics, 3 channels
    let shape = SampleShape::new(ed(Element::U8), 3);
    let u: Vec<u8> = (0..90_000).map(|_| rng.next() as u8).collect();
    let stats = SeriesStats {
        min: true,
        clipped: true,
        flags: true,
        ..SeriesStats::default()
    };
    let clip = ClipRange {
        low: 10.5,
        high: 250.2,
    };
    check_series(
        &u,
        shape,
        spec(5, stats, Some(clip)),
        7,
        &some_flags,
        11,
        (10, 251),
        true,
    );

    // i64 near its ends: exact min and max, sums in f64
    let shape = SampleShape::scalar(ed(Element::I64));
    let w: Vec<i64> = (0..5000).map(|_| rng.next() as i64).collect();
    check_series(
        &w,
        shape,
        spec(4, SeriesStats::all(shape.element), None),
        0,
        &no_flags,
        9,
        (i64::MIN, i64::MAX),
        false,
    );
}

#[test]
fn series_refuses_partial_frames() {
    let shape = SampleShape::new(ed(Element::I16), 3);
    let start = SeriesStart {
        track_id: TrackId::new(1),
        track_number: TrackNum::new(1),
        shape,
        first_item: ItemNum::new(0),
        grid: SeriesGrid::start(0, 0, Magnitude::ONE),
        period: Ratio64::ONE,
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let mut s =
        SeriesSummaries::<i16>::new(start, spec(4, SeriesStats::all(ed(Element::I16)), None))
            .unwrap();
    assert_eq!(
        s.push(&[1, 2, 3, 4], 0),
        Err(BuildError::PartialFrame { stride: 3 })
    );
    s.push(&[1, 2, 3], 0).unwrap();
}

#[test]
fn series_refuses_bad_specs() {
    let start = |shape| SeriesStart {
        track_id: TrackId::new(1),
        track_number: TrackNum::new(1),
        shape,
        first_item: ItemNum::new(0),
        grid: SeriesGrid::start(0, 0, Magnitude::ONE),
        period: Ratio64::ONE,
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let s = |shape, spec| SeriesSummaries::<i16>::new(start(shape), spec).err();
    let all = SeriesStats::all(ed(Element::ComplexI16));
    assert!(
        s(SampleShape::scalar(ed(Element::F32)), spec(6, all, None)).is_some(),
        "element not the scalar"
    );
    assert!(
        s(SampleShape::new(ed(Element::I16), 0), spec(6, all, None)).is_some(),
        "no channels"
    );
    assert!(
        s(SampleShape::scalar(ed(Element::I16)), spec(6, all, None)).is_some(),
        "power of a real element"
    );
    assert!(
        s(
            SampleShape::scalar(ed(Element::I16)),
            spec(3, SeriesStats::all(ed(Element::I16)), None)
        )
        .is_some()
    );
    assert!(
        s(
            SampleShape::scalar(ed(Element::I16)),
            spec(6, SeriesStats::default(), None)
        )
        .is_some()
    );
    assert!(
        s(
            SampleShape::new(ed(Element::ComplexI16), 1),
            spec(6, all, None)
        )
        .is_none()
    );
}

#[test]
fn heads_read_back_and_bad_heads_are_refused() {
    let mut t = EventTree::new(
        TrackId::new(5),
        TrackNum::new(6),
        EventFields {
            flags: true,
            latest_end: true,
        },
        ItemNum::new(100),
    );
    for i in 0..5000i64 {
        t.push(i * 10, i * 10 + 25, (i % 3) as u32).unwrap();
    }
    t.finish().unwrap();
    let blocks = t.take_blocks();
    let b = &blocks[0];
    let h = Summary::read(b).unwrap().head();
    assert_eq!(
        (
            h.track_id.get(),
            h.track_number,
            h.tree,
            h.level,
            h.node_shift
        ),
        (5, TrackNum::new(6), Tree::Events, 0, 11)
    );
    assert_eq!(
        (h.first_item.get(), h.items, h.first_node(), h.node_count()),
        (100, 5000, 0, 3)
    );
    assert_eq!(
        (h.first_tick, h.last_tick, h.latest_end),
        (0, 49_990, 50_015)
    );
    assert_eq!(h.node_items(0), Some((100, 1948)));
    assert_eq!(h.node_items(2), Some((4096, 1004)));
    assert_eq!(h.node_items(3), None);
    // a flipped bit anywhere is a bad CRC; a head that lies with a good CRC is a bad summary
    for at in [5usize, 33, 50, 70, b.len() - 1] {
        let mut x = b.clone();
        x[at] ^= 1;
        assert!(Block::read(&x).is_err());
    }
    let restamp = |x: &mut Vec<u8>| {
        let n = x.len();
        let crc = ww_tape_codecs::crc32c::Crc32c.checksum(&x[..n - 4]);
        x[n - 4..].copy_from_slice(&crc.to_le_bytes());
    };
    for (at, v) in [
        (46usize, 12u8),
        (47, 1),
        (48, 0xff),
        (52, 1),
        (64, 0),
        (12, 9),
    ] {
        let mut x = b.clone();
        x[at] = v;
        if at == 64 {
            x[64..72].fill(0);
        }
        restamp(&mut x);
        assert!(
            matches!(Block::read(&x), Err(BlockError::Summary(_))),
            "byte {at}"
        );
    }
    // a tree this build doesn't know is a later writer's: the block reads, its summary doesn't
    let mut x = b.clone();
    x[44] = 9;
    restamp(&mut x);
    let read = Block::read(&x).expect("a block by its CRC");
    assert_eq!((read.summary_tree(), read.summary_head()), (Some(9), None));
    assert_eq!(Summary::read(&x).err(), Some(SummaryError::UnknownTree(9)));
}

/// An event tree whose items end at the top of the item numbers: the last node's end, `(n + 1) << shift`, is past
/// u64.
#[test]
fn event_tree_at_the_top_of_the_item_numbers() {
    let first = u64::MAX - 100;
    let mut t = EventTree::new(
        TrackId::new(1),
        TrackNum::new(1),
        EventFields::default(),
        ItemNum::new(first),
    );
    for i in 0..50 {
        t.push(i, i, 0).unwrap();
    }
    t.finish().unwrap();
    let blocks = t.take_blocks();
    assert_ne!(blocks, [] as [std::vec::Vec<u8>; 0]);
    for b in &blocks {
        let h = Summary::read(b).unwrap().head();
        assert_eq!((h.first_item.get(), h.items), (first, 50));
    }
}

/// Merging statistics read from a damaged block: a clipped count near u64::MAX stops there instead of overflowing.
#[test]
fn merge_of_huge_clipped_counts() {
    let mut a = ChannelStats::empty(ed(Element::I16));
    a.clipped = u64::MAX - 1;
    let mut b = a;
    b.clipped = 5;
    a.merge(&b, u64::MAX, u64::MAX);
    assert_eq!(a.clipped, u64::MAX);
}

/// A series head whose scale length or level is past its cap is refused before anything is sized by it.
#[test]
fn series_head_caps() {
    let start = SeriesStart {
        track_id: TrackId::new(7),
        track_number: TrackNum::new(1),
        shape: SampleShape::scalar(ed(Element::I16)),
        first_item: ItemNum::new(0),
        grid: SeriesGrid::start(0, 0, Magnitude::pow10(-3)),
        period: Ratio64::int(1000).unwrap(),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let mut s =
        SeriesSummaries::<i16>::new(start, spec(4, SeriesStats::all(ed(Element::I16)), None))
            .unwrap();
    s.push(&[1, 2, 3], 0).unwrap();
    s.finish().unwrap();
    let b = s.take_blocks().remove(0);
    assert!(Summary::read(&b).is_ok());
    let restamp = |x: &mut Vec<u8>| {
        let n = x.len();
        let crc = ww_tape_codecs::crc32c::Crc32c.checksum(&x[..n - 4]);
        x[n - 4..].copy_from_slice(&crc.to_le_bytes());
    };
    for (at, v, cap) in [
        (52usize, SCALE_LEN_MAX as u16 + 1, SCALE_LEN_MAX as u64),
        (45, u16::from(LEVEL_MAX) + 1, u64::from(LEVEL_MAX)),
        (46, u16::from(NODE_SHIFT_MAX) + 1, u64::from(NODE_SHIFT_MAX)),
    ] {
        let mut x = b.clone();
        if at == 52 {
            x[at..at + 2].copy_from_slice(&v.to_le_bytes());
        } else {
            x[at] = v as u8;
        }
        restamp(&mut x);
        assert_eq!(
            Summary::read(&x).unwrap_err(),
            SummaryError::Bound(BoundError {
                value: u64::from(v),
                bound: cap
            }),
            "byte {at}"
        );
    }
}

/// The series track the tests write, on `clock` (1 ns ticks): i16 samples on one channel, one per 1000 ticks.
fn series_track(clock: ClockNum) -> ww_tape::TrackSpec<'static> {
    use shrink_wrap::prelude::*;
    use ww_tape::{GridDef, TrackKind, TrackRepeat, TrackSpec, track_key};
    TrackSpec {
        key: track_key(0x5e, &[ww_tape::Segment::Name("signal")]),
        clock,
        dimensions: RefVec::Slice { slice: &[] },
        items: ww_tape::Items::numbers::<i16>(None),
        label: "signal",
        repeat: TrackRepeat::Stream,
        kind: TrackKind::Series(GridDef::of::<i16>(1, Ratio64::int(1000).unwrap())),
        relations: RefVec::Slice { slice: &[] },
        owner: [0; 32],
        defined_twice: false,
    }
}

/// Define the clock of [series_track] and the track in `defs`: the track's number.
fn define_series(defs: &mut ww_tape::Definitions) -> TrackNum {
    use ww_tape::{ClockOrigin, ClockSpec, clock_key};
    let clock = defs
        .define_clock(ClockSpec {
            key: clock_key(0x5e, &[], 1),
            rate: Magnitude::pow10(9).into(),
            resolution: Magnitude::pow10(-9).into(),
            origin: ClockOrigin::Boot,
            label: "dev",
        })
        .unwrap();
    defs.define_track(series_track(clock)).unwrap()
}

/// The id of [series_track]: what its chunks' heads carry.
fn series_track_id() -> TrackId {
    series_track(ClockNum::new(1)).id()
}

/// Series chunks in an aligned file with their summaries deferred: the summaries fill the gaps in front of the chunk
/// payloads and cost no file space, and a reader finds them all.
#[test]
fn summaries_fill_alignment_gaps() {
    use ww_tape::{
        BlockKind, ChunkHead, Codec, ColumnKind, ColumnSpec, EndMode, FileBlocks, SyncPolicy,
        TapeWriter,
    };
    let shape = SampleShape::scalar(ed(Element::I16));
    let chunk = 32_768usize;
    let chunks = 12;
    let samples: Vec<i16> = (0..chunk * chunks)
        .map(|i| (i as i16).wrapping_mul(31))
        .collect();
    let write = |with_summaries: bool| {
        let mut w = TapeWriter::create_on(ww_tape::MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        w.set_alignment(ww_tape::ALIGNMENT).unwrap();
        let mut defs = ww_tape::Definitions::new();
        let track = define_series(&mut defs);
        let start = SeriesStart {
            track_id: series_track_id(),
            track_number: track,
            shape,
            first_item: ItemNum::new(0),
            grid: SeriesGrid::start(0, 0, Magnitude::pow10(-3)),
            period: Ratio64::int(1000).unwrap(),
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        let mut s =
            SeriesSummaries::<i16>::new(start, spec(10, SeriesStats::all(ed(Element::I16)), None))
                .unwrap();
        let mut chunk_ends = vec![];
        for c in 0..chunks {
            let xs = &samples[c * chunk..(c + 1) * chunk];
            if with_summaries {
                s.push(xs, 0).unwrap();
                for b in s.take_blocks() {
                    w.defer_block(&defs, b).unwrap();
                }
            }
            let bytes: Vec<u8> = xs.iter().flat_map(|x| x.to_le_bytes()).collect();
            let first = (c * chunk) as u64;
            let head = ChunkHead {
                kind: BlockKind::Series,
                track_id: series_track_id(),
                track_number: track,
                first_item: ItemNum::new(first),
                count: chunk as u32,
                first_tick: first as i64 * 1000,
                last_tick: (first as i64 + chunk as i64 - 1) * 1000,
                latest_end: (first as i64 + chunk as i64 - 1) * 1000,
                time_mode: 0,
                end_mode: EndMode::Absent,
                grid: Some(ww_tape::SeriesGrid::start(0, 0, Magnitude::ONE)),
                tile: ww_tape::TileCoords::NONE,
                level: 0,
            };
            let col = ColumnSpec {
                kind: ColumnKind::Samples,
                codec: Codec::RAW,
                param: 0,
                len: bytes.len(),
            };
            w.write_chunk(&defs, &head, &[(col, &bytes)]).unwrap();
            chunk_ends.push(w.bytes());
        }
        if with_summaries {
            s.finish().unwrap();
            for b in s.take_blocks() {
                w.defer_block(&defs, b).unwrap();
            }
        }
        w.close().unwrap();
        (tape.to_vec().unwrap(), chunk_ends)
    };
    let (plain, plain_ends) = write(false);
    let (file, ends) = write(true);
    assert_eq!(ends, plain_ends, "every summary block went into a gap");
    // both pieces end on 4 KiB: the close records' offsets tell what is before them
    let close_at = |f: &[u8]| {
        ww_tape::Tail::read(&f[f.len() - ww_tape::TAIL_LEN..])
            .unwrap()
            .close_offset
    };
    assert!(
        close_at(&file) > close_at(&plain),
        "the last summaries follow the last chunk"
    );
    let mut rd = FileBlocks::new(&file[..]);
    let mut summaries = vec![];
    let mut seq = None;
    while let Some(b) = rd.next_block() {
        let b = b.unwrap();
        if ww_tape::index::is_structural(b.kind) || b.is_repeat() {
            continue;
        }
        assert!(seq.is_none_or(|s| b.seq == s + 1), "seqs ascend");
        seq = Some(b.seq);
        if b.kind == BlockKind::Summary {
            summaries.push(b.bytes().to_vec());
        }
    }
    // the final index lists every summary block under its track, with its level
    let r = ww_tape::TapeReader::open(&file[..]).unwrap();
    let listed: Vec<_> = r
        .track_entries(0, series_track_id())
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == BlockKind::Summary)
        .collect();
    assert_eq!(listed.len(), summaries.len());
    assert!(listed.iter().all(|e| e.tree == 2));
    assert!(listed.iter().any(|e| e.level > 0));
    let levels = series_levels(&summaries);
    assert_eq!(
        levels.keys().filter(|k| k.0 == 0).count(),
        chunk * chunks / 1024
    );
    let top = levels.keys().map(|k| k.0).max().unwrap();
    assert_eq!(levels.keys().filter(|k| k.0 == top).count(), 1);
}

/// Event tree and series blocks of a small fixed workload are the golden file's (`WW_TAPE_GOLDEN=update` rewrites
/// it): one block per line, in hex. Built twice: the same bytes.
#[test]
fn summary_golden() {
    let build = || {
        let mut t = EventTree::new(
            TrackId::new(0xabcd),
            TrackNum::new(2),
            EventFields {
                flags: true,
                latest_end: true,
            },
            ItemNum::new(2000),
        );
        t.set_max_block_bytes(exact_units::Bytes::new(256));
        for i in 0..2200i64 {
            t.push(i * 7 - 3000, i * 7 - 3000 + (i % 13) * 50, 1 << (i % 5))
                .unwrap();
        }
        t.finish().unwrap();
        let mut blocks = t.take_blocks();
        let shape = SampleShape::new(ed(Element::ComplexI16), 2);
        let start = SeriesStart {
            track_id: TrackId::new(0x5e),
            track_number: TrackNum::new(3),
            shape,
            first_item: ItemNum::new(30),
            grid: SeriesGrid::start(30, -100, Magnitude::pow10(-3)),
            period: Ratio64::new(62_500, 3).unwrap(),
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        let mut s =
            SeriesSummaries::<i16>::new(start, spec(4, SeriesStats::all(shape.element), None))
                .unwrap();
        let xs: Vec<i16> = (0..300 * 4)
            .map(|i| ((i * 7919) % 65_536 - 32_768) as i16)
            .collect();
        // a prefix change from milli to micro at sample 170, mid-node
        let (a, b) = xs.split_at((170 - 30) * 4);
        s.push(a, 0x10).unwrap();
        s.set_grid(start.grid.rescaled(Magnitude::pow10(-6)))
            .unwrap();
        s.push(b, 0x10).unwrap();
        s.finish().unwrap();
        blocks.extend(s.take_blocks());
        blocks
    };
    let blocks = build();
    assert_eq!(blocks, build(), "deterministic");
    let mut hex = String::new();
    for b in &blocks {
        Block::read(b).unwrap();
        push_hex(&mut hex, b);
        hex.push('\n');
    }
    let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/v1-summary.hex");
    if std::env::var("WW_TAPE_GOLDEN").as_deref() == Ok("update") {
        std::fs::write(&golden, &hex).unwrap();
    }
    let want = std::fs::read_to_string(&golden)
        .expect("golden/v1-summary.hex: run with WW_TAPE_GOLDEN=update");
    assert!(
        hex == want,
        "the format changed: bytes differ from golden/v1-summary.hex"
    );
}

/// A series block keeps its minimum and maximum at the element's width; a block whose rescaled ends are past the
/// element states the 64-bit element of its kind instead. Both read back exactly.
#[test]
fn min_max_take_the_element_width_or_widen() {
    let blocks = |milli_at: Option<usize>| {
        let shape = SampleShape::new(ed(Element::I16), 1);
        let start = SeriesStart {
            track_id: TrackId::new(0x5f),
            track_number: TrackNum::new(3),
            shape,
            first_item: ItemNum::new(0),
            grid: SeriesGrid::start(0, 0, Magnitude::ONE),
            period: Ratio64::int(10).unwrap(),
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        let stats = SeriesStats::all(shape.element);
        let mut s = SeriesSummaries::<i16>::new(start, spec(4, stats, None)).unwrap();
        s.set_max_block_bytes(exact_units::Bytes::new(256));
        let xs: Vec<i16> = (0..1024)
            .map(|i| if i % 2 == 0 { -30_000 } else { 29_000 })
            .collect();
        let (a, b) = xs.split_at(milli_at.unwrap_or(xs.len()));
        s.push(a, 0).unwrap();
        if !b.is_empty() {
            s.set_grid(start.grid.rescaled(Magnitude::pow10(-3)))
                .unwrap();
            s.push(b, 0).unwrap();
        }
        s.finish().unwrap();
        s.take_blocks()
    };
    let element = |b: &[u8]| match SummaryHead::read(b).unwrap().0.layout {
        Layout::Series { element, .. } => element,
        l => panic!("{l:?}"),
    };
    let narrow = blocks(None);
    assert!(narrow.iter().all(|b| element(b) == ed(Element::I16)));
    let n = scaled_nodes(&narrow);
    assert!(
        n.values()
            .all(|(.., node)| node.channels[0].min[0] == Value::I64(-30_000))
    );
    assert!(
        n.values()
            .all(|(.., node)| node.channels[0].max[0] == Value::I64(29_000))
    );
    // milli then micro: a node across the change holds -30000 · 1000 at the micro scale
    let wide = blocks(Some(1000));
    assert!(wide.iter().any(|b| element(b) == ed(Element::I16)));
    assert!(wide.iter().any(|b| element(b) == ed(Element::I64)));
    let n = scaled_nodes(&wide);
    assert!(
        n.values()
            .any(|(.., node)| node.channels[0].min[0] == Value::I64(-30_000_000))
    );
    let width = |b: &[u8]| {
        let (h, body, nodes) = SummaryHead::read(b).unwrap();
        assert!(matches!(h.layout, Layout::Series { .. }));
        body.len() / nodes
    };
    // per node: minimum and maximum, 2 sums of 8, the clipped count of 8, flags of 4
    let first = |e: Element| wide.iter().find(|b| element(b) == ed(e)).unwrap();
    assert_eq!(width(first(Element::I16)), 2 * 2 + 8 * 3 + 4);
    assert_eq!(width(first(Element::I64)), 2 * 8 + 8 * 3 + 4);
}

#[test]
fn common_scales_and_factors() {
    let (milli, micro) = (Magnitude::pow10(-3), Magnitude::pow10(-6));
    assert_eq!(common_scale(milli, micro), Ok(micro));
    assert_eq!(common_scale(micro, milli), Ok(micro));
    assert_eq!(scale_factor(milli, micro), Ok(1000));
    // 1/1000 and 1/1024: 1/128000, factors 128 and 125
    let k = Magnitude::pow2(-10);
    let c = common_scale(milli, k).unwrap();
    assert_eq!(c, Magnitude::ratio(1, 128_000));
    assert_eq!(
        (scale_factor(milli, c), scale_factor(k, c)),
        (Ok(128), Ok(125))
    );
    assert_eq!(
        common_scale(Magnitude::ONE, Magnitude::ratio(1024, 1)),
        Ok(Magnitude::ONE)
    );
    assert_eq!(
        common_scale(Magnitude::ONE, Magnitude::PI),
        Err(ScaleError::NoCommonScale)
    );
    assert_eq!(
        scale_factor(micro, milli),
        Err(ScaleError::NoCommonScale),
        "not whole"
    );
    assert_eq!(
        scale_factor(Magnitude::pow10(20), Magnitude::ONE),
        Err(ScaleError::Overflow),
        "past 2^53"
    );
    // statistics of no samples rescale to themselves; integer ends that leave their type are refused
    let empty = ChannelStats::empty(ed(Element::I32));
    assert!(same_bits(&empty.rescaled(1000).unwrap(), &empty));
    let mut big = empty;
    big.min[0] = Value::I64(i64::MAX / 10);
    big.max[0] = Value::I64(i64::MAX / 10);
    assert_eq!(big.rescaled(100), Err(ScaleError::Overflow));
    assert_eq!(
        big.rescaled(10).unwrap().max[0],
        Value::I64(i64::MAX / 10 * 10)
    );
}

/// Every node read back with the scale of its block: (level, node) to (first item, items, block scale, node).
fn scaled_nodes(blocks: &[Vec<u8>]) -> BTreeMap<(u8, u64), (u64, u64, Magnitude, SeriesNode)> {
    let mut m = BTreeMap::new();
    for b in blocks {
        let s = Summary::of_block(&Block::read(b).unwrap()).unwrap();
        let h = s.head();
        for i in 0..s.node_count() {
            let (first, items) = h.node_items(i as u64).unwrap();
            let node = s.series_node(i).unwrap();
            assert_eq!(Some(node.scale), s.scale());
            let old = m.insert(
                (h.level, h.first_node() + i as u64),
                (first, items, node.scale, node),
            );
            assert!(old.is_none(), "node written twice");
        }
    }
    m
}

fn int(v: Value) -> i128 {
    match v {
        Value::I64(x) => i128::from(x),
        Value::U64(x) => i128::from(x),
        Value::F64(x) => panic!("a float {x}"),
    }
}

/// A series of `i16` whose scale changes at chosen samples, with the scale and flags of every frame.
struct PrefixSeries {
    data: Vec<i16>,
    stride: usize,
    comps: usize,
    first_item: u64,
    /// The model's unit: a scale every sample's number is a whole multiple of.
    unit: Magnitude,
    scale_of: Vec<Magnitude>,
    flags_of: Vec<u32>,
}

impl PrefixSeries {
    /// One step of `s` in the model's unit.
    fn k(&self, s: Magnitude) -> i128 {
        i128::from(scale_factor(s, self.unit).unwrap())
    }

    /// The frames of `items` items from `first`.
    fn frames(&self, first: u64, items: u64) -> Range<usize> {
        (first - self.first_item) as usize..(first + items - self.first_item) as usize
    }

    /// A sample in the model's unit.
    fn val(&self, f: usize, ch: usize, c: usize) -> i128 {
        i128::from(self.data[f * self.stride + ch * self.comps + c]) * self.k(self.scale_of[f])
    }

    /// Push the samples in pieces of uneven sizes, set a random scale of `scales` at each change in `at` and
    /// finish. Returns the blocks written.
    fn push_all(
        &mut self,
        s: &mut SeriesSummaries<i16>,
        mut grid: SeriesGrid,
        at: &[u64],
        scales: &[Magnitude],
        rng: &mut Rng,
    ) -> Vec<Vec<u8>> {
        let end = self.first_item + self.scale_of.len() as u64;
        let mut blocks = vec![];
        let mut from = self.first_item;
        let mut k_push = 0usize;
        for &to in at.iter().chain([&end]) {
            while from < to {
                let n = (1 + rng.below(70)).min(to - from);
                let r = self.frames(from, n);
                let f = 1u32 << (k_push % 9);
                self.flags_of[r.clone()].fill(f);
                self.scale_of[r.clone()].fill(grid.scale);
                s.push(&self.data[r.start * self.stride..r.end * self.stride], f)
                    .unwrap();
                blocks.extend(s.take_blocks());
                from += n;
                k_push += 1;
            }
            if to < end {
                grid = grid.rescaled(scales[rng.below(scales.len() as u64) as usize]);
                s.set_grid(grid).unwrap();
            }
        }
        s.finish().unwrap();
        blocks.extend(s.take_blocks());
        blocks
    }

    /// Check that a block's scale is the common scale of its samples.
    fn check_block_scales(&self, blocks: &[Vec<u8>]) {
        for b in blocks {
            let sm = Summary::of_block(&Block::read(b).unwrap()).unwrap();
            let h = sm.head();
            let want = self.scale_of[self.frames(h.first_item.get(), h.items)]
                .iter()
                .copied()
                .reduce(|a, b| common_scale(a, b).unwrap())
                .unwrap();
            assert_eq!(
                sm.scale(),
                Some(want),
                "block L{} at {}",
                h.level,
                h.first_item
            );
        }
    }

    /// Check channel `ch` of a node over frames `r`, read with its block's scale `bscale`, against the samples.
    fn check_channel(
        &self,
        st: &ChannelStats,
        ch: usize,
        r: &Range<usize>,
        bscale: Magnitude,
        tag: &str,
    ) {
        let kb = self.k(bscale);
        let kbf = kb as f64;
        for c in 0..self.comps {
            let xs: Vec<i128> = r.clone().map(|f| self.val(f, ch, c)).collect();
            let tag = format!("{tag} ch{ch} c{c}");
            assert_eq!(int(st.min[c]) * kb, *xs.iter().min().unwrap(), "min {tag}");
            assert_eq!(int(st.max[c]) * kb, *xs.iter().max().unwrap(), "max {tag}");
            let sum: i128 = xs.iter().sum();
            assert_eq!(st.sum[c] * kbf, sum as f64, "sum {tag}");
            let sq: f64 = xs.iter().map(|x| (*x as f64).powi(2)).sum();
            assert!(close(st.sum_sq[c] * kbf * kbf, sq, 1e-12), "sum_sq {tag}");
        }
        let clipped = r
            .clone()
            .filter(|&f| {
                (0..self.comps).any(|c| {
                    let x = self.data[f * self.stride + ch * self.comps + c];
                    x == i16::MIN || x == i16::MAX
                })
            })
            .count() as u64;
        assert_eq!(st.clipped, clipped, "clipped {tag}");
        assert_eq!(
            st.flags,
            self.flags_of[r.clone()].iter().fold(0, |a, b| a | b)
        );
        if self.comps == 2 {
            let p: Vec<f64> = r
                .clone()
                .map(|f| (self.val(f, ch, 0) as f64).powi(2) + (self.val(f, ch, 1) as f64).powi(2))
                .collect();
            let mean = p.iter().sum::<f64>() / p.len() as f64;
            let pmax = p.iter().copied().fold(f64::NAN, f64::max);
            let kk = kbf * kbf;
            assert!(
                close(f64::from(st.power_mean) * kk, mean, 1e-6),
                "power mean {tag}"
            );
            assert!(
                close(f64::from(st.power_max) * kk, pmax, 1e-6),
                "power max {tag}"
            );
        }
    }
}

/// Nodes read back by [scaled_nodes].
type ScaledNodes = BTreeMap<(u8, u64), (u64, u64, Magnitude, SeriesNode)>;

/// Check that node `n` at `level` equals its children merged across their scales.
fn check_children_rescaled(got: &ScaledNodes, level: u8, n: u64, node: &SeriesNode, comps: usize) {
    let mut m: Option<(SeriesNode, u64)> = None;
    for c in n << FANOUT_SHIFT..(n + 1) << FANOUT_SHIFT {
        let Some((_, ci, _, cn)) = got.get(&(level - 1, c)) else {
            continue;
        };
        m = Some(match m {
            None => (cn.clone(), *ci),
            Some((mut a, ai)) => {
                a.merge(cn, ai, *ci).unwrap();
                (a, ai + ci)
            }
        });
    }
    let (mut m, _) = m.unwrap();
    let mut p = node.clone();
    let c = common_scale(m.scale, p.scale).unwrap();
    m.rescale(c).unwrap();
    p.rescale(c).unwrap();
    for (a, b) in m.channels.iter().zip(&p.channels) {
        assert_eq!((a.min, a.max), (b.min, b.max), "L{level} n{n}");
        assert_eq!((a.sum, a.clipped, a.flags), (b.sum, b.clipped, b.flags));
        for c in 0..comps {
            assert!(close(a.sum_sq[c], b.sum_sq[c], 1e-12));
        }
        assert!(close(
            f64::from(a.power_mean),
            f64::from(b.power_mean),
            1e-6
        ));
        assert!(close(f64::from(a.power_max), f64::from(b.power_max), 1e-6));
    }
}

/// A series whose scale changes at random samples (prefix changes, a binary prefix too): at every level each node's
/// statistics, read with its block's scale, equal a naive model of the samples in the sample type's unit; minimum
/// and maximum exactly. Every parent equals its children merged across their scales.
#[test]
fn series_prefix_changes_match_naive_model_in_the_unit() {
    let mut rng = Rng(7);
    let scales = [
        Magnitude::pow10(-3),
        Magnitude::pow10(-6),
        Magnitude::pow10(-9),
        Magnitude::pow2(-10),
    ];
    let unit = scales
        .into_iter()
        .reduce(|a, b| common_scale(a, b).unwrap())
        .unwrap();
    for (shape, base_shift, first_item, changes, frames) in [
        (
            SampleShape::scalar(ed(Element::I16)),
            4,
            0u64,
            40,
            9000usize,
        ),
        (
            SampleShape::new(ed(Element::ComplexI16), 2),
            5,
            1000,
            12,
            6000,
        ),
        (SampleShape::new(ed(Element::I16), 3), 4, 77, 1, 3000),
        (SampleShape::scalar(ed(Element::I16)), 4, 5, 2000, 4000),
    ] {
        let element = shape.element;
        let comps = usize::from(components(element));
        let stride = shape.channels as usize * comps;
        let mut series = PrefixSeries {
            data: (0..frames * stride).map(|_| rng.next() as i16).collect(),
            stride,
            comps,
            first_item,
            unit,
            scale_of: vec![scales[0]; frames],
            flags_of: vec![0u32; frames],
        };
        // change points, ascending and distinct, past the first sample
        let mut at: Vec<u64> = (0..changes)
            .map(|_| first_item + 1 + rng.below(frames as u64 - 1))
            .collect();
        at.sort_unstable();
        at.dedup();
        let first = SeriesGrid::start(first_item, 0, scales[0]);
        let start = SeriesStart {
            track_id: TrackId::new(9),
            track_number: TrackNum::new(1),
            shape,
            first_item: ItemNum::new(first_item),
            grid: first,
            period: Ratio64::new(62_500, 3).unwrap(),
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        let mut s =
            SeriesSummaries::<i16>::new(start, spec(base_shift, SeriesStats::all(element), None))
                .unwrap();
        s.set_max_block_bytes(exact_units::Bytes::new(600));
        let blocks = series.push_all(&mut s, first, &at, &scales, &mut rng);
        for (i, scale) in series.scale_of.iter().enumerate() {
            assert_eq!(
                s.timeline().scale(ItemNum::new(first_item + i as u64)),
                Some(*scale)
            );
        }
        let got = scaled_nodes(&blocks);
        let mixed = got.values().filter(|v| !scales.contains(&v.2)).count();
        assert!(changes < 10 || mixed > 0, "some blocks hold two scales");
        series.check_block_scales(&blocks);
        for (&(level, n), (fi, items, bscale, node)) in &got {
            let r = series.frames(*fi, *items);
            for (ch, st) in node.channels.iter().enumerate() {
                series.check_channel(st, ch, &r, *bscale, &format!("L{level} n{n}"));
            }
            if level > 0 {
                check_children_rescaled(&got, level, n, node, comps);
            }
        }
        // the open tail a live reader takes from memory is at its own scale
        let (_, pending) = s.pending(0).unwrap();
        assert!(pending.is_empty(), "nothing pending after finish");
    }
}

/// A change of scale that can't be kept exactly is an error, never a silent mix.
#[test]
fn series_scale_changes_refused() {
    let start = |first: SeriesGrid| SeriesStart {
        track_id: TrackId::new(1),
        track_number: TrackNum::new(1),
        shape: SampleShape::scalar(ed(Element::I64)),
        first_item: ItemNum::new(0),
        grid: first,
        period: Ratio64::ONE,
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let sp = spec(4, SeriesStats::all(ed(Element::I64)), None);
    let first = SeriesGrid::start(0, 0, Magnitude::ONE);
    let mut s = SeriesSummaries::<i64>::new(start(first), sp).unwrap();
    s.push(&[1, 2, 3], 0).unwrap();
    assert_eq!(
        s.set_grid(first.rescaled(Magnitude::PI)),
        Err(BuildError::Scale(ScaleError::NoCommonScale))
    );
    assert!(
        matches!(
            s.set_grid(SeriesGrid::start(3, 2, Magnitude::ONE)),
            Err(BuildError::Series(SeriesError::GridTooClose { first_item })) if first_item == ItemNum::new(3)
        ),
        "a new grid not after the last sample"
    );
    assert!(
        matches!(
            s.set_grid(SeriesGrid::start(4, 9, Magnitude::ONE)),
            Err(BuildError::Series(SeriesError::GridAfterFirst { .. }))
        ),
        "a grid after the next sample"
    );
    // a value that doesn't fit i64 at the finer scale
    s.push(&[i64::MAX / 2], 0).unwrap();
    s.set_grid(first.rescaled(Magnitude::pow10(-3))).unwrap();
    s.push(&[5], 0).unwrap();
    assert_eq!(s.finish(), Err(BuildError::Scale(ScaleError::Overflow)));
    // a pending open node across the change reports it too
    let mut s = SeriesSummaries::<i64>::new(start(first), sp).unwrap();
    s.push(&[i64::MAX / 2], 0).unwrap();
    s.set_grid(first.rescaled(Magnitude::pow10(-3))).unwrap();
    s.push(&[5], 0).unwrap();
    assert_eq!(
        s.pending(0).err(),
        Some(BuildError::Scale(ScaleError::Overflow))
    );
    // a grid that starts after the first sample
    let late = SeriesGrid::start(10, 0, Magnitude::ONE);
    assert!(SeriesSummaries::<i64>::new(start(late), sp).is_err());
}

/// A series block's scale: refused when missing, cut, or not as a scale writes it.
#[test]
fn series_block_scale_is_checked() {
    let shape = SampleShape::scalar(ed(Element::I16));
    let first = SeriesGrid::start(0, 0, Magnitude::pow10(-3));
    let mut s = SeriesSummaries::<i16>::new(
        SeriesStart {
            track_id: TrackId::new(1),
            track_number: TrackNum::new(1),
            shape,
            first_item: ItemNum::new(0),
            grid: first,
            period: Ratio64::ONE,
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        },
        spec(4, SeriesStats::all(shape.element), None),
    )
    .unwrap();
    s.push(&[1i16; 40], 0).unwrap();
    s.finish().unwrap();
    let b = s.take_blocks().remove(0);
    let sm = Summary::of_block(&Block::read(&b).unwrap()).unwrap();
    assert_eq!(sm.scale(), Some(Magnitude::pow10(-3)));
    assert_eq!(&b[52..54], &[2, 0], "a power of ten takes 2 bytes");
    assert_eq!(&b[96..98], &[0xfa, 0x00]);
    let restamp = |x: &mut Vec<u8>| {
        let n = x.len();
        let crc = ww_tape_codecs::crc32c::Crc32c.checksum(&x[..n - 4]);
        x[n - 4..].copy_from_slice(&crc.to_le_bytes());
    };
    for (at, v) in [
        (52usize, 0u8),
        (52, 1),
        (52, 3),
        (52, 0xff),
        (53, 0xff),
        // the first channel or leaf of the block, reserved
        (54, 1),
        (55, 1),
        // a described element whose bytes 28..32 describe none, and those bytes beside a coded element
        (47, Element::DESCRIBED_CODE),
        (28, 1),
        (31, 1),
        (97, 0xff),
    ] {
        let mut x = b.clone();
        x[at] = v;
        restamp(&mut x);
        assert!(
            matches!(Block::read(&x), Err(BlockError::Summary(_))),
            "byte {at} = {v}"
        );
    }
}

/// A series with a period of 62500/3 ticks cut into pieces at arbitrary samples, each piece summarised on its own from
/// the cut: every node lies on the uncut series' grid with its items, statistics and ticks, and only the nodes a cut
/// splits differ.
#[test]
fn series_cut_into_pieces_keeps_node_ticks() {
    let shape = SampleShape::scalar(ed(Element::I16));
    let period = Ratio64::new(62_500, 3).unwrap();
    let segment = SeriesGrid::start(0, 1000, Magnitude::ONE);
    let data: Vec<i16> = (0..9000).map(|i| ((i * 31) % 2000 - 1000) as i16).collect();
    let summarise = |from: usize, to: usize| -> Vec<Vec<u8>> {
        let start = SeriesStart {
            track_id: TrackId::new(77),
            track_number: TrackNum::new(2),
            shape,
            first_item: ItemNum::new(from as u64),
            grid: segment,
            period,
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        let mut s =
            SeriesSummaries::<i16>::new(start, spec(4, SeriesStats::all(ed(Element::I16)), None))
                .unwrap();
        s.push(&data[from..to], 0).unwrap();
        s.finish().unwrap();
        s.take_blocks()
    };
    let tick = |item: u64| segment.tick(period, ItemNum::new(item)).unwrap();
    let ticks_on_grid = |blocks: &[Vec<u8>]| {
        for b in blocks {
            let h = Summary::of_block(&Block::read(b).unwrap()).unwrap().head();
            assert_eq!(h.first_tick, tick(h.first_item.get()), "{h:?}");
            assert_eq!(h.last_tick, tick(h.first_item.get() + h.items - 1), "{h:?}");
        }
    };
    let whole = summarise(0, data.len());
    ticks_on_grid(&whole);
    let uncut = series_levels(&whole);
    let cuts = [0, 1, 1234, 1235, 4096, 5003, 8999, data.len()];
    let mut pieces = BTreeMap::new();
    for w in cuts.windows(2) {
        let blocks = summarise(w[0], w[1]);
        ticks_on_grid(&blocks);
        for (k, v) in series_levels(&blocks) {
            pieces.entry(k).or_insert_with(Vec::new).push(v);
        }
    }
    let mut split = 0;
    for (k, got) in &pieces {
        let (first, items, stats) = &uncut[k];
        if let [(f, n, s)] = got.as_slice()
            && (f, n) == (first, items)
        {
            assert!(same_bits(s, stats), "{k:?}");
        } else {
            // a node a cut splits: its parts lie within the uncut node, apart (a piece's top level is the one where a
            // node covers it, so a short piece adds no part to the levels above)
            let mut parts: Vec<(u64, u64)> = got.iter().map(|g| (g.0, g.1)).collect();
            parts.sort_unstable();
            for p in &parts {
                assert!(
                    p.0 >= *first && p.0 + p.1 <= first + items,
                    "{k:?} {parts:?}"
                );
            }
            assert!(
                parts.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0),
                "{k:?} {parts:?}"
            );
            split += 1;
        }
    }
    assert!(
        pieces.keys().all(|k| uncut.contains_key(k)),
        "no node off the grid"
    );
    assert!(split > 0, "some nodes are split");
}

/// The start of a one-channel series of `element` at scale 10⁻³, one sample per 1000 ticks.
fn start_of(element: ElementDesc, channels: u32) -> SeriesStart {
    SeriesStart {
        track_id: TrackId::new(1),
        track_number: TrackNum::new(1),
        shape: SampleShape::new(element, channels),
        first_item: ItemNum::new(0),
        grid: SeriesGrid::start(0, 0, Magnitude::pow10(-3)),
        period: Ratio64::int(1000).unwrap(),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    }
}

fn spec_of(element: ElementDesc) -> SeriesSummarySpec {
    SeriesSummarySpec {
        base_shift: 6,
        stats: SeriesStats::all(element),
        clip: None,
    }
}

/// 8-bit IQ offset to 127.5 is summarised exactly: `2 · v - 255` in a complex i16 at the grid's scale over 2, and
/// its samples clip at the u8's own ends.
#[test]
fn an_element_with_a_zero_is_summarised_shifted() {
    let mut iq = ed(Element::U8);
    iq.parts = shrink_wrap::prelude::UNib32(2);
    iq.zero = Ratio64::new(255, 2);
    let summary = iq.summary_element();
    assert_eq!(summary, ed(Element::ComplexI16));
    let mut s = SeriesSummaries::<i16>::new(start_of(iq, 1), spec_of(summary)).unwrap();
    let half_milli = Magnitude::pow10(-3)
        .checked_div(Magnitude::ratio(2, 1))
        .unwrap();
    assert_eq!(s.scale(), half_milli);
    // I runs 0 to 255, Q stays at 128
    let samples: Vec<u8> = (0..64u32)
        .flat_map(|i| [(i * 255 / 63) as u8, 128])
        .collect();
    assert_eq!(
        s.push_from(&[1i8, 2], 0).unwrap_err(),
        BuildError::Invalid("samples of another scalar than the element's")
    );
    s.push_from(&samples, 0).unwrap();
    s.finish().unwrap();
    let blocks = s.take_blocks();
    let b = &blocks[0];
    assert_eq!(b[47], Element::ComplexI16.code());
    assert_eq!(&b[28..32], &[0; 4]);
    let sm = Summary::of_block(&Block::read(b).unwrap()).unwrap();
    assert_eq!(sm.scale(), Some(half_milli));
    let st = sm.channel_stats(0, 0).unwrap();
    assert_eq!(st.min, [Value::I64(-255), Value::I64(1)]);
    assert_eq!(st.max, [Value::I64(255), Value::I64(1)]);
    let sum_i: i64 = (0..64i64).map(|i| 2 * (i * 255 / 63) - 255).sum();
    assert_eq!(st.sum, [sum_i as f64, 64.0]);
    assert_eq!(st.clipped, 2, "I at 0 and at 255");
}

/// A 12-bit converter's samples in a u16 are summarised as u16, the head's element described as 12 bits, and they
/// clip at 0 and 4095.
#[test]
fn a_narrow_element_clips_at_its_own_ends() {
    let mut twelve = ed(Element::U16);
    twelve.bits = 12;
    twelve.msb_first = true;
    let mut s = SeriesSummaries::<u16>::new(start_of(twelve, 1), spec_of(twelve)).unwrap();
    let samples: Vec<u16> = (0..64u16).map(|i| i * 65).collect();
    s.push(&samples, 0).unwrap();
    s.finish().unwrap();
    let blocks = s.take_blocks();
    let b = &blocks[0];
    assert_eq!(b[47], Element::DESCRIBED_CODE);
    assert_eq!(
        &b[28..32],
        &[12, 0, 0, 1],
        "a summary's element has no byte order"
    );
    let st = Summary::of_block(&Block::read(b).unwrap())
        .unwrap()
        .channel_stats(0, 0)
        .unwrap();
    assert_eq!(st.max[0], Value::U64(63 * 65));
    assert_eq!(st.clipped, 2, "0 and 4095");
}

/// A head's described element is read only as written: a predefined element, a sign byte past 1, more than 2 parts
/// or a byte order are refused, so every element has one encoding.
#[test]
fn a_described_element_is_read_only_as_written() {
    let mut twelve = ed(Element::U16);
    twelve.bits = 12;
    let mut s = SeriesSummaries::<u16>::new(start_of(twelve, 1), spec_of(twelve)).unwrap();
    s.push(&[7u16; 64], 0).unwrap();
    s.finish().unwrap();
    let b = s.take_blocks().remove(0);
    assert!(Block::read(&b).is_ok());
    for described in [
        [16, 0, 0, 1],
        [12, 0, 2, 1],
        [12, 0, 0, 3],
        [12, 0, 0, 0],
        [0, 0, 0, 1],
        [16, 1, 1, 1],
    ] {
        let mut x = b.clone();
        x[28..32].copy_from_slice(&described);
        let n = x.len();
        let crc = ww_tape_codecs::crc32c::Crc32c.checksum(&x[..n - 4]);
        x[n - 4..].copy_from_slice(&crc.to_le_bytes());
        assert!(
            matches!(Block::read(&x), Err(BlockError::Summary(_))),
            "{described:?}"
        );
    }
}

/// A series writer refuses an element it keeps no summaries of: more than 2 parts, an invalid description, a scalar
/// type other than the summary element's.
#[test]
fn series_refuses_elements_without_summaries() {
    let mut three = ed(Element::I16);
    three.parts = shrink_wrap::prelude::UNib32(3);
    assert!(SeriesSummaries::<i16>::new(start_of(three, 1), spec_of(ed(Element::I16))).is_err());
    let mut none = ed(Element::I16);
    none.bits = 0;
    assert!(SeriesSummaries::<i16>::new(start_of(none, 1), spec_of(ed(Element::I16))).is_err());
    assert!(
        SeriesSummaries::<i32>::new(start_of(ed(Element::I16), 1), spec_of(ed(Element::I16)))
            .is_err()
    );
    let mut iq = ed(Element::U8);
    iq.zero = Ratio64::new(255, 2);
    assert!(
        SeriesSummaries::<u8>::new(start_of(iq, 1), spec_of(ed(Element::U8))).is_err(),
        "the statistics of a zero are an i16"
    );
}

/// [Summary::read] takes only a summary block: the bytes of a good block of another kind are refused by their kind.
#[test]
fn summary_read_refuses_another_kind() {
    let mut t = EventTree::new(
        TrackId::new(1),
        TrackNum::new(1),
        EventFields::default(),
        ItemNum::new(0),
    );
    for i in 0..100 {
        t.push(i, i, 0).unwrap();
    }
    t.finish().unwrap();
    let b = t.take_blocks().remove(0);
    assert!(Summary::read(&b).is_ok());
    let mut x = b.clone();
    x[5] = ww_tape::BlockKind::Events.to_u8();
    let n = x.len();
    let crc = ww_tape_codecs::crc32c::Crc32c.checksum(&x[..n - 4]);
    x[n - 4..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        Summary::read(&x).unwrap_err(),
        SummaryError::NotSummary(NotSummary::Kind(ww_tape::BlockKind::Events))
    );
}
