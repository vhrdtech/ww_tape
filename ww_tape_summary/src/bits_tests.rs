//! Bit summaries against the samples they summarise: every node of every level, folds at many zooms, the bytes.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::*;
use crate::tests::{Rng, push_hex};
use ww_tape::{
    Block, Element, ElementDesc, ItemNum, Magnitude, Ratio64, SampleShape, SeriesGrid, TrackId,
    TrackNum,
};

/// Bit summaries of `2^base` samples a level-0 node.
fn bits_spec(base: u8) -> SeriesSummarySpec {
    SeriesSummarySpec {
        base_shift: base,
        stats: SeriesStats::default(),
        clip: None,
    }
}

fn start(element: Element, channels: u32, first_item: u64) -> SeriesStart {
    SeriesStart {
        track_id: TrackId::new(0xb1),
        track_number: TrackNum::new(4),
        shape: SampleShape::new(ElementDesc::of(element), channels),
        first_item: ItemNum::new(first_item),
        grid: SeriesGrid::start(first_item, 1000, Magnitude::ONE),
        period: Ratio64::int(1000).unwrap(),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    }
}

/// The blocks of `data` (frames of `channels` bits) from sample `first_item` on, pushed in batches of the lengths
/// `pushes` cycles through.
fn bit_blocks(
    data: &[bool],
    channels: u32,
    base: u8,
    first_item: u64,
    pushes: &[usize],
) -> Vec<Vec<u8>> {
    let mut s =
        SeriesSummaries::<bool>::new(start(Element::Bool, channels, first_item), bits_spec(base))
            .unwrap();
    let stride = channels as usize;
    let frames = data.len() / stride;
    let mut blocks = vec![];
    let (mut at, mut k) = (0, 0);
    while at < frames {
        let n = pushes[k % pushes.len()].min(frames - at);
        s.push(&data[at * stride..(at + n) * stride], 0).unwrap();
        blocks.extend(s.take_blocks());
        at += n;
        k += 1;
    }
    s.finish().unwrap();
    blocks.extend(s.take_blocks());
    blocks
}

/// The bits of `xs`, counted straight from the samples.
fn model(xs: &[bool]) -> BitStats {
    let mut s = BitStats {
        first: xs[0],
        last: xs[xs.len() - 1],
        ones: xs.iter().filter(|x| **x).count() as u64,
        ..BitStats::default()
    };
    for i in 1..xs.len() {
        if xs[i] != xs[i - 1] {
            s.transitions += 1;
            if s.first_edge == 0 {
                s.first_edge = i as u64;
            }
            s.last_edge = i as u64;
        }
    }
    s
}

/// Every node of every block: (level, node, channel) to (first item, items, bits).
fn bit_levels(blocks: &[Vec<u8>]) -> BTreeMap<(u8, u64, u16), (u64, u64, BitStats)> {
    let mut m = BTreeMap::new();
    for b in blocks {
        let s = Summary::of_block(&Block::read(b).unwrap()).unwrap();
        let h = s.head();
        assert_eq!(h.tree, Tree::Bits);
        let Layout::Bits { channels } = h.layout else {
            panic!("a bits block")
        };
        assert_eq!(s.scale(), None, "bits have no scale");
        for i in 0..s.node_count() {
            let (first, items) = h.node_items(i as u64).unwrap();
            let node = s.series_node(i).unwrap();
            assert!(node.channels.is_empty(), "no statistics");
            for ch in 0..channels {
                let bits = s.bit_stats(ch, i).unwrap();
                assert_eq!(node.bits[usize::from(ch)], bits);
                let old = m.insert(
                    (h.level, h.first_node() + i as u64, ch),
                    (first, items, bits),
                );
                assert!(old.is_none(), "node written twice");
            }
            assert_eq!(s.bit_stats(channels, i), None, "past the last channel");
        }
        assert_eq!(s.bit_stats(0, s.node_count()), None, "past the last node");
        assert_eq!(s.channel_stats(0, 0), None, "no statistics in a bits block");
    }
    m
}

/// The samples of channel `ch` among items `[from, to)` of `data` (frames of `channels` bits from item `first_item`).
fn channel(
    data: &[bool],
    channels: usize,
    first_item: u64,
    ch: usize,
    from: u64,
    to: u64,
) -> Vec<bool> {
    let (a, b) = ((from - first_item) as usize, (to - first_item) as usize);
    data[a * channels..b * channels]
        .iter()
        .skip(ch)
        .step_by(channels)
        .copied()
        .collect()
}

/// Check every node of every level against the samples, and every parent against its children merged in order.
fn check_bits(data: &[bool], channels: u32, base: u8, first_item: u64, pushes: &[usize]) {
    let blocks = bit_blocks(data, channels, base, first_item, pushes);
    let got = bit_levels(&blocks);
    let chans = channels as usize;
    let end = first_item + (data.len() / chans) as u64;
    let top = got.keys().map(|k| k.0).max().unwrap();
    for level in 0..=top {
        let shift = base + FANOUT_SHIFT * level;
        for n in (first_item >> shift)..=((end - 1) >> shift) {
            let from = (n << shift).max(first_item);
            let to = ((n + 1) << shift).min(end);
            for ch in 0..chans {
                let (fi, count, s) = got[&(level, n, ch as u16)];
                assert_eq!((fi, count), (from, to - from), "L{level} n{n}");
                let want = model(&channel(data, chans, first_item, ch, from, to));
                assert_eq!(s, want, "L{level} n{n} ch{ch}");
                if level > 0 {
                    let mut merged: Option<(BitStats, u64)> = None;
                    for c in (n << FANOUT_SHIFT)..((n + 1) << FANOUT_SHIFT) {
                        let Some(&(_, items, child)) = got.get(&(level - 1, c, ch as u16)) else {
                            continue;
                        };
                        merged = Some(match merged {
                            None => (child, items),
                            Some((mut m, k)) => {
                                m.merge(&child, k, items);
                                (m, k + items)
                            }
                        });
                    }
                    assert_eq!(
                        merged.map(|m| m.0),
                        Some(s),
                        "L{level} n{n}: children merged"
                    );
                }
            }
        }
    }
    assert_eq!(
        got.keys().filter(|k| k.0 == top).count(),
        chans,
        "one node on top"
    );
}

/// `len` samples of one channel: true with chance `1 / one_in`.
fn noisy(rng: &mut Rng, len: usize, one_in: u64) -> Vec<bool> {
    (0..len)
        .map(|_| rng.next().is_multiple_of(one_in))
        .collect()
}

/// `len` samples of one channel that keep their value for 70 to 130 samples: a flag that changes every ~100 ms at
/// 1 kHz.
fn regular(rng: &mut Rng, len: usize) -> Vec<bool> {
    let mut out = Vec::with_capacity(len);
    let mut v = false;
    while out.len() < len {
        let n = 70 + (rng.next() % 61) as usize;
        out.extend(std::iter::repeat_n(v, n));
        v = !v;
    }
    out.truncate(len);
    out
}

/// Frames of `channels` channels from one sample source per channel.
fn frames(chans: &[Vec<bool>]) -> Vec<bool> {
    let len = chans[0].len();
    (0..len)
        .flat_map(|i| chans.iter().map(move |c| c[i]))
        .collect()
}

/// All false, all true, mixed nodes, flags that change every ~100 samples and noise: every node of every level is
/// what the samples give, from item 0 and from inside a node, pushed in batches across node boundaries.
#[test]
fn bit_summaries_match_the_samples() {
    let mut rng = Rng(11);
    let len = 20_000;
    let low = vec![false; len];
    let high = vec![true; len];
    let reg = regular(&mut rng, len);
    let noise = noisy(&mut rng, len, 5);
    // runs of true now and then: whole nodes of one value beside mixed ones
    let bursts: Vec<bool> = (0..len)
        .map(|i| (i / 300) % 7 == 3 || i % 997 == 0)
        .collect();
    for (data, chans) in [
        (low.clone(), 1),
        (high.clone(), 1),
        (reg.clone(), 1),
        (noise.clone(), 1),
        (frames(&[low, high, reg, noise, bursts]), 5),
    ] {
        for base in [4, 6, 10] {
            for first_item in [0, 37, 1 << 20] {
                for pushes in [&[1000][..], &[1, 63, 64, 65, 333]] {
                    check_bits(&data, chans, base, first_item, pushes);
                }
            }
        }
    }
}

/// A change at a node's edge lies in neither node: each holds one value, the ends show the change, and the parent
/// counts it at the place of the later node's first sample.
#[test]
fn a_change_at_a_node_edge_is_in_the_parent() {
    // 16 samples a level-0 node, each node of one value, the value changing at every node's first sample
    let data: Vec<bool> = (0..512).map(|i| (i / 16) % 2 == 1).collect();
    let got = bit_levels(&bit_blocks(&data, 1, 4, 0, &[100]));
    for n in 0..32u64 {
        let (_, _, s) = got[&(0, n, 0)];
        let v = n % 2 == 1;
        assert_eq!(s.state(), if v { BitState::High } else { BitState::Low });
        assert_eq!(
            (s.first, s.last, s.transitions, s.first_edge, s.last_edge),
            (v, v, 0, 0, 0)
        );
        assert_eq!(s.ones, if v { 16 } else { 0 });
    }
    let (_, _, p) = got[&(1, 0, 0)];
    assert_eq!(p.state(), BitState::Mixed);
    assert_eq!(
        (p.transitions, p.first_edge, p.last_edge, p.ones),
        (15, 16, 240, 128)
    );
    assert_eq!((p.first, p.last), (false, true));
    // the change at the edge of the two level-1 nodes is the top node's
    let (_, _, top) = got[&(2, 0, 0)];
    assert_eq!(
        (top.transitions, top.first_edge, top.last_edge),
        (31, 16, 496)
    );
    // a change on a node's last sample: an edge at 15 of 16
    let data: Vec<bool> = (0..32).map(|i| i % 16 == 15).collect();
    let got = bit_levels(&bit_blocks(&data, 1, 4, 0, &[32]));
    let (_, _, s) = got[&(0, 0, 0)];
    assert_eq!(
        (s.first, s.last, s.transitions, s.first_edge, s.last_edge),
        (false, true, 1, 15, 15)
    );
    let (_, _, p) = got[&(1, 0, 0)];
    assert_eq!((p.transitions, p.first_edge, p.last_edge), (3, 15, 31));
}

/// A viewer folds the nodes of one level into columns of any width: every fold of consecutive nodes is what the
/// samples under it give, at every level and many column widths.
#[test]
fn nodes_fold_into_columns_at_every_zoom() {
    let mut rng = Rng(23);
    let len = 60_000;
    let data = frames(&[regular(&mut rng, len), noisy(&mut rng, len, 9)]);
    let first_item = 5;
    let base = 6;
    let got = bit_levels(&bit_blocks(&data, 2, base, first_item, &[1000]));
    let end = first_item + len as u64;
    let top = got.keys().map(|k| k.0).max().unwrap();
    for level in 0..=top {
        let shift = base + FANOUT_SHIFT * level;
        let nodes: Vec<u64> = ((first_item >> shift)..=((end - 1) >> shift)).collect();
        for width in [1usize, 2, 3, 7, 16, 50, nodes.len()] {
            for column in nodes.chunks(width) {
                for ch in 0..2u16 {
                    let mut fold: Option<(BitStats, u64, u64)> = None;
                    for n in column {
                        let (from, items, s) = got[&(level, *n, ch)];
                        fold = Some(match fold {
                            None => (s, from, items),
                            Some((mut f, at, k)) => {
                                f.merge(&s, k, items);
                                (f, at, k + items)
                            }
                        });
                    }
                    let (f, from, items) = fold.unwrap();
                    let want = model(&channel(
                        &data,
                        2,
                        first_item,
                        ch.into(),
                        from,
                        from + items,
                    ));
                    assert_eq!(f, want, "L{level} width {width} from {from} ch{ch}");
                }
            }
        }
    }
}

/// What the summaries of a flag at 1 kHz for 60 s take: the bit summaries against the numeric statistics a `u8`
/// series of the same samples keeps, at 64 and 1024 samples a node. Both are the same bytes for any samples.
#[test]
fn bit_summaries_take_fewer_bytes_than_statistics() {
    let len = 60_000;
    let mut rng = Rng(7);
    let bytes = |blocks: &[Vec<u8>]| blocks.iter().map(Vec::len).sum::<usize>();
    let numeric = |xs: &[bool], base: u8, stats: SeriesStats| {
        let mut s = SeriesSummaries::<u8>::new(
            start(Element::U8, 1, 0),
            SeriesSummarySpec {
                base_shift: base,
                stats,
                clip: None,
            },
        )
        .unwrap();
        let v: Vec<u8> = xs.iter().map(|x| u8::from(*x)).collect();
        s.push(&v, 0).unwrap();
        s.finish().unwrap();
        bytes(&s.take_blocks())
    };
    let u8_all = SeriesStats::all(ElementDesc::of(Element::U8));
    let min_max_sum = SeriesStats {
        min: true,
        max: true,
        sum: true,
        ..SeriesStats::default()
    };
    let mut table = String::new();
    for (name, xs) in [
        ("regular", regular(&mut rng, len)),
        ("noisy", noisy(&mut rng, len, 5)),
    ] {
        for base in [6, 10] {
            let bits = bytes(&bit_blocks(&xs, 1, base, 0, &[1000]));
            writeln!(
                table,
                "{name} base {base}: bits {bits}, u8 all {}, u8 min max sum {}, raw {}",
                numeric(&xs, base, u8_all),
                numeric(&xs, base, min_max_sum),
                len / 8
            )
            .unwrap();
        }
    }
    let want = "\
regular base 6: bits 5974, u8 all 47556, u8 min max sum 25884, raw 7500
regular base 10: bits 884, u8 all 3224, u8 min max sum 1842, raw 7500
noisy base 6: bits 5974, u8 all 47556, u8 min max sum 25884, raw 7500
noisy base 10: bits 884, u8 all 3224, u8 min max sum 1842, raw 7500
";
    assert_eq!(table, want);
}

/// Bit summary blocks of a small fixed workload are the golden file's (`WW_TAPE_GOLDEN=update` rewrites it): one
/// block per line, in hex. Built twice: the same bytes.
#[test]
fn bit_summary_golden() {
    let build = || {
        let data: Vec<bool> = (0..600u32)
            .flat_map(|i| [i % 37 < 11, (i * 7919) % 13 == 0, i >= 300])
            .collect();
        let mut s =
            SeriesSummaries::<bool>::new(start(Element::Bool, 3, 30), bits_spec(4)).unwrap();
        s.set_max_block_bytes(exact_units::Bytes::new(256));
        s.push(&data, 0).unwrap();
        s.finish().unwrap();
        s.take_blocks()
    };
    let blocks = build();
    assert_eq!(blocks, build(), "deterministic");
    let mut hex = String::new();
    for b in &blocks {
        Block::read(b).unwrap();
        push_hex(&mut hex, b);
        hex.push('\n');
    }
    let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/v1-bit-summary.hex");
    if std::env::var("WW_TAPE_GOLDEN").as_deref() == Ok("update") {
        std::fs::write(&golden, &hex).unwrap();
    }
    let want = std::fs::read_to_string(&golden)
        .expect("golden/v1-bit-summary.hex: run with WW_TAPE_GOLDEN=update");
    assert!(
        hex == want,
        "the format changed: bytes differ from golden/v1-bit-summary.hex"
    );
}

/// A series of bits declares no statistics and no clip range; a series of numbers declares statistics.
#[test]
fn a_series_of_bits_declares_no_statistics() {
    let bits = |spec| SeriesSummaries::<bool>::new(start(Element::Bool, 1, 0), spec).err();
    assert_eq!(bits(bits_spec(4)), None);
    let refused = Some(BuildError::Invalid(
        "statistics or a clip range of a series of bits",
    ));
    let mut with_stats = bits_spec(4);
    with_stats.stats.max = true;
    assert_eq!(bits(with_stats), refused);
    let mut with_clip = bits_spec(4);
    with_clip.clip = Some(ClipRange {
        low: 0.0,
        high: 1.0,
    });
    assert_eq!(bits(with_clip), refused);
    assert_eq!(
        SeriesStats::all(ElementDesc::of(Element::Bool)),
        SeriesStats::default()
    );
    let numbers = SeriesSummaries::<u8>::new(start(Element::U8, 1, 0), bits_spec(4)).err();
    assert_eq!(numbers, Some(BuildError::Invalid("no statistics")));
}

/// Merging no samples changes nothing, and merging into no samples takes the next node whole.
#[test]
fn merging_empty_nodes() {
    let a = BitStats {
        first: true,
        last: false,
        ones: 3,
        transitions: 1,
        first_edge: 3,
        last_edge: 3,
    };
    let mut m = a;
    m.merge(&BitStats::default(), 5, 0);
    assert_eq!(m, a);
    let mut m = BitStats::default();
    m.merge(&a, 0, 5);
    assert_eq!(m, a);
}
