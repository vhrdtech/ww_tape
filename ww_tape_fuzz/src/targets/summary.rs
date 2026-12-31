//! ww_tape summary blocks on any bytes, and trees built from the input: reading never panics, every accessor of a
//! good summary block stays in bounds, and every block a builder writes reads back with its nodes covering the items,
//! also across prefix changes of a series, whose nodes then merge at a common scale.
use ww_tape::ItemNum;
use ww_tape::TrackId;
use ww_tape::TrackNum;
use ww_tape::{
    Block, BlockId, Element, ElementDesc, EventFields, Magnitude, Ratio64, SampleShape, SeriesGrid,
    SessionTag, set_id,
};
use ww_tape_summary::{
    EventTree, ItemRun, SeriesStart, SeriesStats, SeriesSummaries, SeriesSummarySpec, Stat,
    Summary, Tree,
};

/// Look at everything a summary block read from `data` gives.
pub(crate) fn walk(data: &[u8]) {
    let Ok(b) = Block::read(data) else { return };
    let Some(s) = Summary::of_block(&b) else {
        return;
    };
    let h = s.head();
    assert_eq!(h.node_count(), s.node_count() as u64);
    assert!(
        h.tile.len() <= ww_tape::grid::GRID_FIXED_AXES_MAX,
        "a tile has at most the fixed axes a grid can"
    );
    assert!(
        h.tile.is_empty() || h.node_count() == 0 || s.series_node(0).is_some(),
        "only series trees name a tile"
    );
    for i in 0..s.node_count() {
        let (first, items) = h
            .node_items(i as u64)
            .expect("every node of a read block has items");
        assert!(
            items >= 1 || h.tree == Tree::Levels,
            "a node covers an item"
        );
        assert!(first >= h.first_item.get(), "nodes follow each other");
        let _ = s.event_node(i);
        let _ = s.series_node(i);
        for ch in 0..4 {
            let _ = s.channel_stats(ch, i);
            if let Some(b) = s.bit_stats(ch, i) {
                assert_eq!(h.tree, Tree::Bits, "bits only in a bits tree");
                let _ = b.state();
            }
            for stat in Stat::ALL {
                for c in 0..3 {
                    if let Some(col) = s.series_column(stat, ch, c) {
                        assert_eq!(col.len(), s.node_count());
                        assert!(col.get(i).is_some(), "a column holds every item");
                    }
                }
            }
        }
    }
    assert_eq!(s.scale().is_some(), h.tree == Tree::Series);
    let mut copy = b.bytes().to_vec();
    let id = BlockId::new(
        SessionTag::from_u32(b.session.get().wrapping_add(1)),
        b.seq.wrapping_add(1),
    );
    set_id(&mut copy, id).expect("a good block renumbers");
    assert!(Block::read(&copy).is_ok(), "the copy reads");
}

/// Every block reads back, and the level-0 nodes cover `[first, end)` once.
fn check(blocks: &[Vec<u8>], first: u64, end: u64) {
    let mut covered = 0u64;
    for b in blocks {
        walk(b);
        let s = Summary::of_block(&Block::read(b).expect("written good")).expect("a summary");
        let h = s.head();
        assert!(
            h.tile.is_empty()
                == (Block::read(b).expect("written good").kind == ww_tape::BlockKind::Summary),
            "a tile's block is of kind 17, a block of no tile of kind 6"
        );
        assert!(h.first_item.get() >= first, "a child starts in its parent");
        assert!(
            h.first_item.get() + h.items <= end,
            "a child ends in its parent"
        );
        if h.level == 0 {
            covered += h.items;
        }
    }
    if end > first {
        assert_eq!(covered, end - first);
    }
}

pub fn summary(data: &[u8]) {
    walk(data);
    if data.len() < 4 {
        return;
    }
    let first = u64::from(u16::from_le_bytes([data[0], data[1]])) * 37;
    let fields = EventFields {
        flags: data[2] & 1 != 0,
        latest_end: data[2] & 2 != 0,
    };
    let body = &data[4..];

    // an event tree: each input byte is a gap, a span length, flags, or a run
    let mut tree = EventTree::new(
        TrackId::new(1),
        TrackNum::new(1),
        fields,
        ItemNum::new(first),
    );
    tree.set_max_block_bytes(exact_units::Bytes::new(
        96 + 64 * u32::from(data[3] % 8 + 1),
    ));
    let mut t = i64::from(data[3]) - 128;
    for &x in body {
        t += i64::from(x >> 2);
        let end = if fields.latest_end {
            t + i64::from(x & 3) * 1000
        } else {
            t
        };
        let r = if x & 0x80 != 0 {
            let room = 2048 - tree.next_item().get() % 2048;
            tree.push_run(ItemRun {
                count: room.min(u64::from(x & 0x3f) + 1),
                first_tick: t,
                last_tick: t + 5,
                flags: u32::from(x),
                latest_end: end.max(t + 5),
            })
        } else {
            tree.push(t, end, u32::from(x & 3))
        };
        if r.is_err() {
            break;
        }
        t += 5;
    }
    let end = tree.next_item();
    tree.finish().expect("finishes");
    check(&tree.take_blocks(), first, end.get());

    // a series of complex i16 from the input bytes
    let shape = SampleShape::new(
        ElementDesc::of(Element::ComplexI16),
        1 + u32::from(data[3] % 3),
    );
    // a grid tile's tree where the input says so: an item is a time step of the tile's cells
    let (tile, cells) = if data[2] & 4 != 0 {
        let coords = [u32::from(data[0]), u32::from(data[1]), u32::MAX];
        let axes = 1 + usize::from(data[2] >> 3) % 3;
        (
            ww_tape::TileCoords::new(&coords[..axes]).expect("at most 3 axes"),
            1 + u64::from(data[2] >> 5),
        )
    } else {
        (ww_tape::TileCoords::NONE, 1)
    };
    let lanes = shape.lanes().expect("lanes") as usize * cells as usize;
    let xs: Vec<i16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    let xs = &xs[..xs.len() / lanes * lanes];
    let start = SeriesStart {
        track_id: TrackId::new(2),
        track_number: TrackNum::new(2),
        shape,
        first_item: ItemNum::new(first),
        grid: SeriesGrid::start(first, -5, Magnitude::pow10(-3)),
        period: Ratio64::new(3, 2).expect("a ratio"),
        tile,
        tile_cells: cells,
    };
    let spec = SeriesSummarySpec {
        base_shift: 4 + data[2] % 3,
        stats: SeriesStats::all(ElementDesc::of(Element::ComplexI16)),
        clip: None,
    };
    let mut s = SeriesSummaries::<i16>::new(start, spec).expect("a valid spec");
    s.set_max_block_bytes(exact_units::Bytes::new(512));
    let mut grid = start.grid;
    for (i, part) in xs
        .chunks(lanes * (1 + usize::from(data[3] % 5)))
        .enumerate()
    {
        // a prefix change (milli, micro, nano) where a part's first number says so
        if part.first().is_some_and(|x| x % 5 == 0) && s.next_item() > ItemNum::new(first) {
            let e = -3 - 3 * (part[0] / 5).rem_euclid(3) as i8;
            grid = grid.rescaled(Magnitude::pow10(e));
            s.set_grid(grid).expect("an i16 rescaled to nano fits");
        }
        s.push(part, i as u32).expect("pushes");
    }
    s.finish().expect("finishes");
    let blocks = s.take_blocks();
    for b in &blocks {
        let h = Block::read(b)
            .expect("written good")
            .summary_head()
            .expect("a summary");
        assert_eq!(h.tile, tile, "every block names the tree's tile");
        // minimum and maximum at the summary element's width, or widened when a rescaled one is past it
        let ww_tape::summary::Layout::Series { element, .. } = h.layout else {
            unreachable!("a series tree's blocks have a series layout")
        };
        let summary = ElementDesc::of(Element::ComplexI16);
        assert!(
            element == summary || element == ww_tape::summary::widened(summary),
            "the block's element {element:?}"
        );
        assert!(b.len() <= 512, "a widened block stays within its size");
    }
    check(&blocks, first, first + (xs.len() / lanes) as u64);
    // every node of every block merges with every other at their common scale
    let nodes: Vec<_> = blocks
        .iter()
        .flat_map(|b| {
            let s = Summary::of_block(&Block::read(b).expect("written good")).expect("a summary");
            (0..s.node_count())
                .map(|i| s.series_node(i).expect("a series node"))
                .collect::<Vec<_>>()
        })
        .collect();
    if let Some((head, rest)) = nodes.split_first() {
        let mut all = head.clone();
        for n in rest {
            all.merge(n, 1, 1).expect("decimal scales merge");
        }
    }

    // a series of bits, each input byte 8 samples of its channels
    let channels = 1 + usize::from(data[3] % 3);
    let bits: Vec<bool> = body
        .iter()
        .flat_map(|x| (0..8).map(move |k| x >> k & 1 != 0))
        .collect();
    let bits = &bits[..bits.len() / channels * channels];
    let start = SeriesStart {
        shape: SampleShape::new(ElementDesc::of(Element::Bool), channels as u32),
        grid: SeriesGrid::start(first, -5, Magnitude::ONE),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
        ..start
    };
    let spec = SeriesSummarySpec {
        base_shift: 4 + data[2] % 3,
        stats: SeriesStats::default(),
        clip: None,
    };
    let mut s = SeriesSummaries::<bool>::new(start, spec).expect("a valid spec");
    s.set_max_block_bytes(exact_units::Bytes::new(256));
    for part in bits.chunks(channels * (1 + usize::from(data[3] % 7) * 9)) {
        s.push(part, 0).expect("pushes");
    }
    s.finish().expect("finishes");
    check(
        &s.take_blocks(),
        first,
        first + (bits.len() / channels) as u64,
    );
}
