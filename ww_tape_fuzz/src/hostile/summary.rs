//! Summary blocks of events, series and bits: the head (tree, level, node shift, element, fields, channels, scale
//! length, item range, ticks), the scale bytes, a grid tile's axis count and coordinates after the scale (kind 17, or
//! kind 6 and 17 swapped) and the node values.

use ww_tape::ItemNum;

use super::{Draw, Field, HEADER_FIELDS, HEADER_LEN, LEN_FIELD, get, hit, hit_some, put, seal};
use ww_tape::TrackId;
use ww_tape::TrackNum;
use ww_tape::grid::GRID_FIXED_AXES_MAX;
use ww_tape::{
    Element, ElementDesc, EventFields, Magnitude, Ratio64, SampleShape, SeriesGrid, TileCoords,
};
use ww_tape_summary::{
    EventTree, ItemRun, NODE_SHIFT_MAX, SCALE_LEN_MAX, SUMMARY_FIXED_LEN, SeriesStart, SeriesStats,
    SeriesSummaries, SeriesSummarySpec,
};

/// The fields of a summary head after the block header.
const HEAD_FIELDS: [Field; 16] = [
    Field::new(28, 4, &[]),
    Field::new(32, 8, &[]),
    Field::new(40, 4, &[]),
    Field::new(44, 1, &[1, 2, 3]),
    Field::new(45, 1, &[15, 16, NODE_SHIFT_MAX as u64]),
    Field::new(
        46,
        1,
        &[
            NODE_SHIFT_MAX as u64,
            SeriesSummarySpec::BASE_SHIFT_MAX as u64,
            11,
        ],
    ),
    Field::new(47, 1, &[12, 13]),
    Field::new(48, 2, &[0b1111]),
    Field::new(50, 2, &[ww_tape::series::SERIES_CHANNELS_MAX as u64]),
    Field::new(52, 2, &[SCALE_LEN_MAX as u64]),
    Field::new(54, 2, &[]),
    Field::new(56, 8, &[]),
    Field::new(64, 8, &[1 << 62]),
    Field::new(72, 8, &[]),
    Field::new(80, 8, &[]),
    Field::new(88, 8, &[]),
];

/// The blocks of an event tree of items drawn from the input.
fn events(d: &mut Draw<'_>) -> Vec<Vec<u8>> {
    let fields = EventFields {
        flags: d.bool(),
        latest_end: d.bool(),
    };
    let first = u64::from(d.u16()) * 37;
    let mut tree = EventTree::new(
        TrackId::new(1),
        TrackNum::new(1),
        fields,
        ItemNum::new(first),
    );
    // at most 96 + 64 * 8
    let bytes = u32::try_from(96 + 64 * d.range(1, 8)).unwrap_or(u32::MAX);
    tree.set_max_block_bytes(exact_units::Bytes::new(bytes));
    let mut t = i64::from(d.u8()) - 128;
    let mut r = d.bits();
    for _ in 0..=d.below(64) {
        let x = r.u8();
        t += i64::from(x >> 2);
        let pushed = if x & 0x80 != 0 {
            let room = 2048 - tree.next_item().get() % 2048;
            tree.push_run(ItemRun {
                count: room.min(r.u64() % 0x1_0000 + 1),
                first_tick: t,
                last_tick: t + 5,
                flags: u32::from(x),
                latest_end: t + 5 + i64::from(x & 3),
            })
        } else {
            tree.push(t, t + i64::from(x & 3), u32::from(x & 3))
        };
        if pushed.is_err() {
            break;
        }
        t += 5;
    }
    if tree.finish().is_err() {
        return vec![];
    }
    tree.take_blocks()
}

/// A grid tile drawn from the input with the cells of one of its time steps, or a series' none and 1.
fn tile(d: &mut Draw<'_>) -> (TileCoords, u64) {
    if !d.bool() {
        return (TileCoords::NONE, 1);
    }
    let coords: Vec<u32> = (0..d.range(1, 3))
        .map(|_| [0, 1, d.u32(), u32::MAX][d.below(4)])
        .collect();
    let tile = TileCoords::new(&coords).expect("at most 3 axes");
    (tile, d.range(1, 4) as u64)
}

/// The blocks of series summaries of samples drawn from the input: a series', or a grid tile's whose items are time
/// steps of its cells.
fn series(d: &mut Draw<'_>) -> Vec<Vec<u8>> {
    let (tile, cells) = tile(d);
    let element = ElementDesc::of(if d.bool() {
        Element::ComplexI16
    } else {
        Element::I16
    });
    let shape = SampleShape::new(element, 1 + d.below(3) as u32);
    let lanes = shape.lanes().expect("lanes") as usize * cells as usize;
    let first = u64::from(d.u16());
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
        base_shift: 4 + d.below(3) as u8,
        stats: SeriesStats::all(element),
        clip: None,
    };
    let Ok(mut s) = SeriesSummaries::<i16>::new(start, spec) else {
        return vec![];
    };
    s.set_max_block_bytes(exact_units::Bytes::new(512));
    let mut grid = start.grid;
    let mut r = d.bits();
    for i in 0..d.below(12) {
        let part: Vec<i16> = (0..lanes * (1 + r.below(40)))
            .map(|_| r.u64() as i16)
            .collect();
        if r.u8().is_multiple_of(5) && s.next_item() > ItemNum::new(first) {
            grid = grid.rescaled(Magnitude::pow10(-3 - 3 * r.below(3) as i8));
            if s.set_grid(grid).is_err() {
                break;
            }
        }
        if s.push(&part, i as u32).is_err() {
            break;
        }
    }
    if s.finish().is_err() {
        return vec![];
    }
    s.take_blocks()
}

/// The blocks of bit summaries of bits drawn from the input: a series', or a grid tile's.
fn bit_series(d: &mut Draw<'_>) -> Vec<Vec<u8>> {
    let (tile, cells) = tile(d);
    let shape = SampleShape::new(ElementDesc::of(Element::Bool), 1 + d.below(3) as u32);
    let lanes = shape.lanes().expect("lanes") as usize * cells as usize;
    let first = u64::from(d.u16());
    let start = SeriesStart {
        track_id: TrackId::new(3),
        track_number: TrackNum::new(3),
        shape,
        first_item: ItemNum::new(first),
        grid: SeriesGrid::start(first, -5, Magnitude::ONE),
        period: Ratio64::new(3, 2).expect("a ratio"),
        tile,
        tile_cells: cells,
    };
    let spec = SeriesSummarySpec {
        base_shift: 4 + d.below(3) as u8,
        stats: SeriesStats::default(),
        clip: None,
    };
    let Ok(mut s) = SeriesSummaries::<bool>::new(start, spec) else {
        return vec![];
    };
    s.set_max_block_bytes(exact_units::Bytes::new(256));
    let mut r = d.bits();
    for _ in 0..d.below(12) {
        let part: Vec<bool> = (0..lanes * (1 + r.below(80)))
            .map(|_| r.u8() < 64)
            .collect();
        if s.push(&part, 0).is_err() {
            break;
        }
    }
    if s.finish().is_err() {
        return vec![];
    }
    s.take_blocks()
}

/// A summary block of an event tree, series summaries or bit summaries drawn from the input, whose head, scale or
/// node values take hostile values.
pub fn summary(data: &[u8]) -> Vec<u8> {
    let mut d = Draw::new(data);
    let mut blocks = if d.bool() {
        events(&mut d)
    } else if d.below(3) == 0 {
        bit_series(&mut d)
    } else {
        series(&mut d)
    };
    if blocks.is_empty() {
        // one item of an event tree
        let mut tree = EventTree::new(
            TrackId::new(1),
            TrackNum::new(1),
            EventFields::default(),
            ItemNum::new(0),
        );
        tree.push(0, 0, 0).expect("an item");
        tree.finish().expect("a tree of one item finishes");
        blocks = tree.take_blocks();
    }
    let i = d.below(blocks.len());
    let mut b = blocks.swap_remove(i);
    let body_at = HEADER_LEN + SUMMARY_FIXED_LEN;
    match d.u8() % 12 {
        9 => hit(&mut d, &mut b, LEN_FIELD),
        10 => {
            // kind 17 on a series block, kind 6 on a tile's: the scale's bytes or the coordinates misread; or the
            // retired bit that marked a tile's block, which a reader ignores
            if d.bool() {
                let kind = get(&b, 5, 1) ^ u64::from(6 ^ ww_tape::BlockKind::TileSummary.to_u8());
                put(&mut b, 5, 1, kind);
            } else {
                let flags = get(&b, 6, 2) ^ (1 << 5);
                put(&mut b, 6, 2, flags);
            }
        }
        11 => hit_tile(&mut d, &mut b),
        1 | 2 => {
            let f = HEADER_FIELDS[d.below(HEADER_FIELDS.len())];
            hit(&mut d, &mut b, f);
        }
        3 => {
            // a byte of the scale or the node values
            let at = body_at + d.below(b.len().saturating_sub(body_at + 4).max(1));
            hit(&mut d, &mut b, Field::new(at, 1, &[]));
        }
        4 => {
            // a node value: 8 bytes in a column
            let at = body_at + d.below(b.len().saturating_sub(body_at + 12).max(1));
            hit(&mut d, &mut b, Field::new(at, 8, &[]));
        }
        _ => hit_some(&mut d, &mut b, &HEAD_FIELDS),
    }
    seal(&mut b);
    b
}

/// Write a hostile value over the axis count or one coordinate of the tile after the scale of summary block `b`,
/// where the field lies before the CRC.
pub(crate) fn hit_tile(d: &mut Draw<'_>, b: &mut [u8]) {
    let tile_at = HEADER_LEN + SUMMARY_FIXED_LEN + get(b, HEADER_LEN + 52, 2) as usize;
    let axis = d.below(4);
    let f = if axis == 0 {
        Field::new(
            tile_at,
            1,
            &[GRID_FIXED_AXES_MAX as u64, GRID_FIXED_AXES_MAX as u64 + 1],
        )
    } else {
        Field::new(tile_at + 1 + 4 * (axis - 1), 4, &[u32::MAX as u64])
    };
    if f.at + f.width <= b.len().saturating_sub(4) {
        hit(d, b, f);
    }
}
