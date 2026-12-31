//! Summary blocks: the stored levels of a track's summary tree, their head and framing.
//!
//! This module writes and checks a summary block's head, so a reader checks a summary block and an index lists it
//! without decoding a node ([SummaryHead::read], [Block::summary_head](crate::Block::summary_head)). Building the
//! nodes ([SummaryWriter] aside) and reading them is the crate `ww_tape_summary`, which re-exports this module.
//!
//! A track's items (an event track's items, a series' samples) are grouped into **nodes** over item numbers, not over
//! time: a node at level 0 holds `2^shift` items, a node one level up the nodes of 16 nodes below. Node `n` of a level
//! covers items `[n << shift, (n + 1) << shift)` of the track, numbered from the track's first item, so nodes of two
//! tape pieces of one track line up, and a piece's first and last node may hold fewer items (a *partial* node).
//!
//! - **Event item tree** ([Tree::Events]): nodes of 2048 items at level 0. A node holds the first item's start, the
//!   last item's start, the OR of the items' flags and, for spans, the latest end of any item. Counts are implicit.
//!   An overview of a track reads only the level whose nodes are about as many as the pixels, never the items.
//! - **Series summaries** ([Tree::Series]): nodes of `2^base_shift` samples at level 0 ([SeriesSummarySpec]). A node
//!   holds per channel the statistics the track declares ([SeriesStats]); no ticks, since a series' sample ticks
//!   follow from the grids its chunks carry and its period.
//! - **Bit summaries** ([Tree::Bits]): the tree of a series of `Bool` samples, nodes as a series' ([BitFields]). A node
//!   holds per channel its first and last value, the count of true samples, the count of transitions and where the
//!   first and last transition lie: what a digital row draws at any zoom without the samples.
//!
//! - **Levels summaries** ([Tree::Levels]): what each digital signal of a levels track did in a run of its chunks. One
//!   node a block, of any length ([levels](crate::levels)): its body is laid out there, not here.
//!
//! Every statistic merges: a parent is its 16 children merged (`EventNode::merge`, `ChannelStats::merge`), in item
//! order, so a reader building coarser bins (a view cache) gets what the writer would have written.
//!
//! # Scales
//!
//! A series chunk may change the scale of the stored numbers (an autoranging device changes prefix), and nodes run
//! over sample indexes, so a node may hold samples of two scales. Such a node is kept at their common scale
//! (`common_scale`: the largest scale both are whole multiples of, `10⁻⁶` for `10⁻³` and `10⁻⁶`): every number of the
//! coarser samples is multiplied by a whole factor, so minimum and maximum stay exact integers and sums don't mix
//! scales (`ChannelStats::rescaled`, `SeriesNode::merge`). A summary block states its scale: the common scale of
//! all its nodes, which it stores at that scale, so a block is read alone, without the chunks. Merging nodes
//! of two blocks (a view cache across a change of scale) goes through `SeriesNode::merge`, which brings both to their
//! common scale first; two scales with no common scale (a ratio that isn't a fraction of integers) are refused, never
//! mixed.
//!
//! A summary block ([BlockKind::Summary], kind 6, or [BlockKind::TileSummary], kind 17, for a tile's tree) holds a batch of consecutive nodes of one level of one track. The block
//! header's count (bytes 12..16) is the number of nodes; bytes 28..32 describe a series' element when byte 47 is
//! 13, else they are zero:
//!
//! ```text
//! off size field
//!  28  u8  bits of one part of a described element (ElementDesc::bits), 0 for a coded element and for events
//!  29  u8  its exponent bits, 0 for an integer
//!  30  u8  bit 0 signed, bit 1 msb_first (always 0: a summary's element has no byte order)
//!  31  u8  its parts, 1 or 2
//!  32 u64  track id (TrackDef::id)
//!  40 u32  track number (TrackDef::number)
//!  44  u8  tree: 1 events, 2 series, 3 bits, 4 levels (Tree); another is a later tree (SummaryError::UnknownTree)
//!  45  u8  level, 0 and up
//!  46  u8  node shift: a node holds 2^shift items (events: 11 + 4 · level; series and bits: base_shift + 4 · level;
//!          levels: 0, its one node holds the items the block covers)
//!  47  u8  element of a series' summaries: an Element code, or 13 for the element bytes 28..32 describe
//!          (ElementDesc::summary_element, or widened); 12 (Bool) for bits; 0 for events
//!  48 u16  fields: the statistics stored (EventFields, SeriesStats bits, BitFields)
//!  50 u16  channels of a series or bits, 1 and up; 0 for events
//!  52 u16  scale length: bytes of the scale after the head, 1 to SCALE_LEN_MAX for a series, 0 for events and bits
//!  54 u16  first channel or leaf of this block: reserved, 0 (the block's channels start at channel 0); a reader
//!          refuses another value
//!  56 u64  first item: the first item the block covers (the first node's first item, or later in a partial node)
//!  64 u64  items the block covers, 1 and up (levels: 0 and up); the nodes are those holding items [first, first + items)
//!  72 i64  first tick: the first covered item's start
//!  80 i64  last tick: the last covered item's start, at least the first tick
//!  88 i64  latest end: the largest end of a covered item, at least the last tick
//!  96 ...  scale of a series: what a stored minimum, maximum or sum is worth in the sample type's unit, as the
//!          shrink_wrap bytes of an exact_units Magnitude (10⁻³ is fa 00); squares and powers are at its square
//! 96+s ... a tile's block only (kind 17, TileSummary): u8 fixed axes a, 1 to GRID_FIXED_AXES_MAX, then a × u32 tile
//!          coordinates, as a grid chunk's head carries them (TileCoords)
//!  ...  ... body: columns of n values each, n the node count, little-endian, back to back
//! len-4 u32 CRC over bytes 0..len-4, as in every block
//! ```
//!
//! Event body: first ticks (i64), last ticks (i64), then flags ORs (u32) when [EventFields::flags], then latest ends
//! (i64) when [EventFields::latest_end].
//!
//! Series body: for each statistic the block holds, in the order of [Stat::ALL], for each channel, for each component
//! of a sample (2 for a pair's minimum, maximum, sum and sum of squares, else 1), one column. Value widths:
//! minimum and maximum the width of the block's element ([min_max_width]: 1, 2, 4 or 8 bytes, an integer of the
//! element's sign, f32 or f64), sum and sum of squares f64, clipped count u64, flags u32, mean and maximum power f32.
//! The block's element is the samples' [summary element](ElementDesc::summary_element): for an element with a zero
//! `p/q`, `q · sample - p` in a signed integer of twice the container's bits, at the block's scale over `q`. A block
//! with a node whose minimum or maximum, at its scale, is past that element states the 64-bit element of its kind
//! instead ([widened]).
//!
//! Bits body: for each field of [BitFields::ALL], for each channel, one column (two for the edges: first, then last).
//! The ends are a u8 per node: bit 0 the value of the node's first sample, bit 1 of its last, the other bits zero.
//! The counts and edges take [bit_width] bytes each, by the block's node shift: 1 below a shift of 8, 2 below 16, 4
//! below 32, else 8, so a node's count of `2^shift` samples fits. The ones count the true samples, the transitions
//! the samples that differ from the sample before them in the node. An edge is the place of such a sample, counted
//! from the node's first covered sample; 0 when the node has none. A transition between the last sample of one node
//! and the first of the next is in neither: the ends show it.
//!
//! # Tiles
//!
//! A grid's chunks each hold one tile ([grid](crate::grid#tiles)), and each tile has a series tree of its own: an item
//! is a time step of the tile, a node summarises the tile's cells over its time run, every cell a sample of the
//! statistics. Its blocks are of kind [BlockKind::TileSummary] and carry the tile's coordinates after the
//! scale ([SummaryHead::tile]); their index entries carry the tile number, as the tile's chunks' do. A series, of no
//! fixed axes, has one tree of kind [BlockKind::Summary] blocks, as before grids. A reader that doesn't know kind 17
//! skips a tile's block by its length, as a block it doesn't know.
//!
//! Summary blocks are small (a few KiB) and rebuilt from the data when lost. In an aligned file the writer places them
//! in the gap before the next aligned chunk payload ([TapeWriter::defer_block](crate::TapeWriter::defer_block)).

use crate::{ItemNum, TrackId};
use exact_units::Magnitude;
use shrink_wrap::prelude::*;

use zerocopy::FromBytes;
use zerocopy::little_endian::{I64, U16, U32, U64};

use crate::{
    BlockKind, BoundError, CRC_LEN, FromFile, HEADER_LEN, Header, MAGIC, MAX_BLOCK_LEN, TrackNum,
    VERSION,
};

use crate::grid::GRID_FIXED_AXES_MAX;
use crate::{Element, ElementDesc, TileCoords};
mod spec;
mod wire;
pub use spec::{
    ClipRange, SeriesStats, SeriesSummarySpec, Stat, components, is_bits, is_complex,
    min_max_width, widened,
};
use wire::HeadLayout;

/// Bytes of the summary head after the block header (32..96).
pub const SUMMARY_FIXED_LEN: usize = 64;
/// Where the scale starts: after the block header and the summary head.
const SCALE_AT: usize = HEADER_LEN + SUMMARY_FIXED_LEN;
/// Where the tree byte is, the one byte read before the tree is known.
const TREE_AT: usize = core::mem::offset_of!(HeadLayout, tree);
/// Bytes of a summary block without scale and body.
pub const SUMMARY_MIN_LEN: usize = SCALE_AT + CRC_LEN;
/// Node shift of the event tree at level 0: 2048 items.
pub const EVENT_BASE_SHIFT: u8 = 11;
/// Log2 of the nodes of one level merged into one node of the level above: 16.
pub const FANOUT_SHIFT: u8 = 4;
/// Largest node shift: a node holds at most 2^62 items.
pub const NODE_SHIFT_MAX: u8 = 62;
pub use crate::series::SCALE_LEN_MAX;
/// Highest level of a tree: a node of the level above would hold more than `2^NODE_SHIFT_MAX` items, so neither tree
/// grows past it.
pub const LEVEL_MAX: u8 = NODE_SHIFT_MAX / FANOUT_SHIFT;

/// Node shift of `level` in a tree whose level-0 nodes hold `2^base` items; None past a u8.
pub fn level_shift(base: u8, level: u8) -> Option<u8> {
    FANOUT_SHIFT.checked_mul(level)?.checked_add(base)
}

/// `v >> shift`, 0 for a shift past 63: the quotient by `2^shift`.
fn shr(v: u64, shift: u8) -> u64 {
    v.checked_shr(u32::from(shift)).unwrap_or(0)
}

/// The items of node `n` (nodes of `2^shift` items, numbered from item 0) among items `[from, from + count)`: its
/// first item and how many; None when it holds none of them.
pub fn node_span(n: u64, shift: u8, from: u64, count: u64) -> Option<(u64, u64)> {
    let last = from.checked_add(count.checked_sub(1)?)?;
    let (first_node, last_node) = (shr(from, shift), shr(last, shift));
    if n < first_node || n > last_node {
        return None;
    }
    // n is past the first node, so shift < 64; n · 2^shift <= last, no bit lost
    let start = if n == first_node {
        from
    } else {
        n.checked_shl(u32::from(shift))?
    };
    let end = if n == last_node {
        last
    } else {
        // the node's last item: its start with every bit below the shift set
        start | !u64::MAX.checked_shl(u32::from(shift))?
    };
    Some((start, end.checked_sub(start)?.checked_add(1)?))
}

/// Which kind of tree a summary block belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Tree {
    /// The item tree of an event track.
    Events,
    /// The summaries of a fixed-rate series.
    Series,
    /// The summaries of a fixed-rate series of bits ([Element::Bool]).
    Bits,
    /// What the signals of a levels track did in runs of its chunks.
    Levels,
}

impl Tree {
    /// Whether the tree is a series': of numbers or of bits, a tile's tree in a grid.
    pub fn is_series(self) -> bool {
        matches!(self, Self::Series | Self::Bits)
    }

    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Events),
            2 => Some(Self::Series),
            3 => Some(Self::Bits),
            4 => Some(Self::Levels),
            _ => None,
        }
    }

    pub(crate) fn to_u8(self) -> u8 {
        match self {
            Self::Events => 1,
            Self::Series => 2,
            Self::Bits => 3,
            Self::Levels => 4,
        }
    }
}

/// What an event tree stores besides the first and last tick of each node.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EventFields {
    /// The OR of the items' flags words: the track has a flags column.
    pub flags: bool,
    /// The latest end of any item: the track holds spans.
    pub latest_end: bool,
}

impl EventFields {
    const FLAGS: u16 = 1;
    const LATEST_END: u16 = 2;

    fn bits(self) -> u16 {
        (if self.flags { Self::FLAGS } else { 0 })
            | (if self.latest_end { Self::LATEST_END } else { 0 })
    }

    fn from_bits(v: u16) -> Option<Self> {
        if v & !(Self::FLAGS | Self::LATEST_END) != 0 {
            return None;
        }
        Some(Self {
            flags: v & Self::FLAGS != 0,
            latest_end: v & Self::LATEST_END != 0,
        })
    }

    /// Bytes of one node: first and last tick, then the flags OR and the latest end when stored.
    pub fn node_len(self) -> usize {
        match (self.flags, self.latest_end) {
            (false, false) => 16,
            (true, false) => 20,
            (false, true) => 24,
            (true, true) => 28,
        }
    }
}

/// What a bit summary stores per channel and node: the format's fixed set, all of [Self::ALL].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BitFields {
    /// The values of the node's first and last sample: a u8, bit 0 and bit 1.
    Ends,
    /// The count of true samples.
    Ones,
    /// The count of samples that differ from the sample before them in the node.
    Transitions,
    /// The places of the first and last such sample from the node's first covered sample, 0 for none: two columns.
    Edges,
}

impl BitFields {
    /// Every field, in the order a summary block stores them.
    pub const ALL: [Self; 4] = [Self::Ends, Self::Ones, Self::Transitions, Self::Edges];

    /// The fields word of a bits head: every field's bit, `1 <<` its place in [Self::ALL].
    pub const WORD: u16 = 0b1111;

    /// Bytes per channel and node of the field in a block of `node_shift`.
    pub fn node_len(self, node_shift: u8) -> usize {
        let w = bit_width(node_shift);
        match self {
            Self::Ends => 1,
            Self::Ones | Self::Transitions => w,
            Self::Edges => w.saturating_mul(2),
        }
    }
}

/// Bytes of a count or edge of a bit summary block of `node_shift`: the fewest of 1, 2, 4 or 8 that hold
/// `2^node_shift`, a whole node's count.
pub const fn bit_width(node_shift: u8) -> usize {
    match node_shift {
        0..8 => 1,
        8..16 => 2,
        16..32 => 4,
        _ => 8,
    }
}

/// Bytes per channel and node of a bit summary block of `node_shift`: the ends and four counts or edges of
/// [bit_width] bytes.
pub const fn bit_node_len(node_shift: u8) -> usize {
    match bit_width(node_shift) {
        1 => 5,
        2 => 9,
        4 => 17,
        _ => 33,
    }
}

/// What a summary block covers: the fixed part of its head.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SummaryHead {
    /// [TrackDef::id](crate::TrackDef::id).
    pub track_id: TrackId,
    /// [TrackDef::number](crate::TrackDef::number).
    pub track_number: TrackNum,
    pub tree: Tree,
    pub level: u8,
    /// A node holds `2^node_shift` items.
    pub node_shift: u8,
    /// What the block stores per node.
    pub layout: Layout,
    /// The first item the block covers.
    pub first_item: ItemNum,
    /// Items the block covers, 1 and up.
    pub items: u64,
    /// The first covered item's start.
    pub first_tick: i64,
    /// The last covered item's start.
    pub last_tick: i64,
    /// The largest end of a covered item; the last tick for instants and series.
    pub latest_end: i64,
    /// The tile of a grid whose tree the block belongs to; none for a series and an event tree.
    pub tile: TileCoords,
}

/// What a summary block stores per node, by its tree.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a head is read once per block; a boxed scale would cost Copy"
)]
pub enum Layout {
    Events(EventFields),
    Series {
        /// The element the statistics are kept in ([ElementDesc::summary_element], or [widened] when a minimum or
        /// maximum is past it): at most 2 parts, no byte order, no zero.
        element: ElementDesc,
        channels: u16,
        stats: SeriesStats,
        /// What a stored minimum, maximum or sum of every node in the block is worth in the sample type's unit.
        scale: Magnitude,
    },
    /// A series of bits: every field of [BitFields] per channel.
    Bits {
        channels: u16,
    },
    /// One node of `body_len` bytes, all of the body.
    Levels {
        body_len: u32,
    },
}

impl SummaryHead {
    /// Number of the first node: the node holding [Self::first_item].
    pub fn first_node(&self) -> u64 {
        shr(self.first_item.get(), self.node_shift)
    }

    /// Nodes in the block, 1 and up; 0 for a head the format refuses (no items, or items past u64).
    pub fn node_count(&self) -> u64 {
        if self.tree == Tree::Levels {
            return 1;
        }
        self.items
            .checked_sub(1)
            .and_then(|k| self.first_item.checked_add(k))
            .and_then(|last| shr(last.get(), self.node_shift).checked_sub(self.first_node()))
            .and_then(|k| k.checked_add(1))
            .unwrap_or(0)
    }

    /// The items of node `i` of the block (0 is [Self::first_node]): first item and count, fewer than `2^shift` in a
    /// partial node at either end, all of the block's in a levels tree; None when `i` is not below [Self::node_count].
    pub fn node_items(&self, i: u64) -> Option<(u64, u64)> {
        if self.tree == Tree::Levels {
            return (i == 0).then_some((self.first_item.get(), self.items));
        }
        let n = self.first_node().checked_add(i)?;
        node_span(n, self.node_shift, self.first_item.get(), self.items)
    }

    /// Bytes of one node in the body; None past a usize.
    fn node_len(&self) -> Option<usize> {
        match self.layout {
            Layout::Events(f) => Some(f.node_len()),
            Layout::Series {
                element,
                channels,
                stats,
                ..
            } => stats.node_len(element).checked_mul(usize::from(channels)),
            Layout::Bits { channels } => {
                bit_node_len(self.node_shift).checked_mul(usize::from(channels))
            }
            Layout::Levels { body_len } => usize::try_from(body_len).ok(),
        }
    }

    /// Read and check the summary block `block`: its head, its body as long as the head says, and its node count. A
    /// reader that decodes no node still checks a block this way.
    ///
    /// `block` is exactly the block's bytes. The header is checked here ([MAGIC], this
    /// [VERSION], kind [BlockKind::Summary] or [BlockKind::TileSummary], a length field equal to the bytes handed over: else
    /// [SummaryError::NotSummary]), the CRC is not: the caller checks it, as [Block::read](crate::Block::read) does.
    /// A tree this build doesn't know is [SummaryError::UnknownTree], read before the rest of the head.
    pub fn read(block: &[u8]) -> Result<(Self, &[u8], usize), SummaryError> {
        let short = SummaryError::Invalid("shorter than the head");
        let header = Header::of(block).ok_or(short)?;
        if header.magic != MAGIC {
            return Err(SummaryError::NotSummary(NotSummary::Magic));
        }
        if header.version != VERSION {
            return Err(SummaryError::NotSummary(NotSummary::Version(
                header.version,
            )));
        }
        let kind = BlockKind::from_u8(header.kind);
        if !kind.is_summary() {
            return Err(SummaryError::NotSummary(NotSummary::Kind(kind)));
        }
        let stated = header.len.get();
        if usize::try_from(stated).ok() != Some(block.len()) {
            return Err(SummaryError::NotSummary(NotSummary::Length {
                stated,
                bytes: block.len(),
            }));
        }
        // a later tree may lay out its head another way: only the tree byte is read before it is known
        let tree = block
            .get(TREE_AT)
            .copied()
            .filter(|_| block.len() >= TREE_AT + 1 + CRC_LEN)
            .ok_or(short)?;
        let tree = Tree::from_u8(tree).ok_or(SummaryError::UnknownTree(tree))?;
        let (head_scale_body, _crc) = block
            .split_last_chunk::<CRC_LEN>()
            .filter(|(b, _)| b.len() >= SCALE_AT)
            .ok_or(short)?;
        let (h, after) = HeadLayout::ref_from_prefix(head_scale_body)
            .ok()
            .ok_or(short)?;
        if h.first_channel.get() != 0 {
            return Err(SummaryError::Invalid("reserved bytes not zero"));
        }
        let element = h.element;
        let described = h.described;
        if element != Element::DESCRIBED_CODE && described != [0; 4] {
            return Err(SummaryError::Invalid("reserved bytes not zero"));
        }
        let fields = h.fields.get();
        let scale_len = FromFile::new(h.scale_len.get()).at_most(SCALE_LEN_MAX)?;
        let (scale_bytes, rest) = after
            .split_at_checked(scale_len)
            .ok_or(SummaryError::Invalid("scale past the end"))?;
        let (tile, body) = if kind == BlockKind::TileSummary {
            read_tile(rest)?
        } else {
            (TileCoords::NONE, rest)
        };
        // a channel takes at least 4 bytes of every node
        let channels_max = u16::try_from(body.len()).unwrap_or(u16::MAX);
        let channels = FromFile::new(h.channels.get()).bounded(channels_max)?;
        let layout = match tree {
            Tree::Events => {
                if element != 0 || channels != 0 || scale_len != 0 {
                    return Err(SummaryError::Invalid(
                        "element, channels or scale in an event tree",
                    ));
                }
                Layout::Events(
                    EventFields::from_bits(fields)
                        .ok_or(SummaryError::Invalid("unknown fields"))?,
                )
            }
            Tree::Series => Layout::Series {
                element: read_element(element, described)?,
                channels,
                stats: SeriesStats::from_bits(fields)
                    .ok_or(SummaryError::Invalid("unknown statistics"))?,
                scale: read_scale(scale_bytes)?,
            },
            Tree::Bits => {
                if element != Element::Bool.code() || scale_len != 0 {
                    return Err(SummaryError::Invalid(
                        "an element other than Bool, or a scale, in a bits tree",
                    ));
                }
                if fields != BitFields::WORD {
                    return Err(SummaryError::Invalid("unknown bit fields"));
                }
                Layout::Bits { channels }
            }
            Tree::Levels => {
                if element != 0 || channels != 0 || scale_len != 0 || fields != 0 {
                    return Err(SummaryError::Invalid(
                        "element, channels, scale or fields in a levels tree",
                    ));
                }
                Layout::Levels {
                    // the body lies in the block, whose length is a u32
                    body_len: u32::try_from(body.len()).unwrap_or(u32::MAX),
                }
            }
        };
        let first_item = h.first_item.get();
        let head = Self {
            track_id: TrackId::new(h.track_id.get()),
            track_number: TrackNum::try_new(h.track_number.get())
                .ok_or(SummaryError::Invalid("track 0"))?,
            tree,
            level: FromFile::new(h.level).bounded(LEVEL_MAX)?,
            node_shift: FromFile::new(h.node_shift).bounded(NODE_SHIFT_MAX)?,
            layout,
            first_item: ItemNum::new(first_item),
            // items past u64::MAX - first_item would number past u64
            items: FromFile::new(h.items.get()).bounded(!first_item)?,
            first_tick: h.first_tick.get(),
            last_tick: h.last_tick.get(),
            latest_end: h.latest_end.get(),
            tile,
        };
        head.check()?;
        // a node takes at least 4 bytes of the body
        let nodes = FromFile::new(header.count.get()).within(body.len())?;
        if u64::try_from(nodes).ok() != Some(head.node_count()) {
            return Err(SummaryError::Invalid(
                "node count differs from the head's items",
            ));
        }
        if head
            .node_len()
            .and_then(|len| nodes.checked_mul(len))
            .is_none_or(|len| len != body.len())
        {
            return Err(SummaryError::Invalid("body length differs from the head"));
        }
        Ok((head, body, nodes))
    }

    /// Check what a head can say on its own.
    fn check(&self) -> Result<(), SummaryError> {
        if self.items == 0 && self.tree != Tree::Levels {
            return Err(SummaryError::Invalid("no items"));
        }
        if self.first_item.checked_add(self.items).is_none() {
            return Err(SummaryError::Invalid("item numbers past u64"));
        }
        if self.node_shift > NODE_SHIFT_MAX {
            return Err(SummaryError::Invalid("node shift past 62"));
        }
        if !self.tile.is_empty() && !self.tree.is_series() {
            return Err(SummaryError::Invalid("a tile in an event or levels tree"));
        }
        if self.last_tick < self.first_tick || self.latest_end < self.last_tick {
            return Err(SummaryError::Invalid(
                "ticks out of order: first, last, latest end",
            ));
        }
        match (self.tree, self.layout) {
            (Tree::Events, Layout::Events(f)) => {
                if level_shift(EVENT_BASE_SHIFT, self.level) != Some(self.node_shift) {
                    return Err(SummaryError::Invalid("event node shift not 11 + 4 · level"));
                }
                if !f.latest_end && self.latest_end != self.last_tick {
                    return Err(SummaryError::Invalid(
                        "latest end of instants not the last tick",
                    ));
                }
            }
            (
                Tree::Series,
                Layout::Series {
                    element,
                    channels,
                    stats,
                    ..
                },
            ) => {
                if FANOUT_SHIFT
                    .checked_mul(self.level)
                    .is_none_or(|min| self.node_shift < min)
                {
                    return Err(SummaryError::Invalid("series node shift below 4 · level"));
                }
                if channels == 0 {
                    return Err(SummaryError::Invalid("a series has no channels"));
                }
                if stats.is_empty() {
                    return Err(SummaryError::Invalid("no statistics"));
                }
                if !summary_element_valid(&element) {
                    return Err(SummaryError::Invalid(
                        "an element no summary is kept in: invalid, a byte order, a zero or over 2 parts",
                    ));
                }
                if (stats.power_mean || stats.power_max) && !is_complex(element) {
                    return Err(SummaryError::Invalid("power of a real element"));
                }
                if self.latest_end != self.last_tick {
                    return Err(SummaryError::Invalid(
                        "latest end of a series not the last tick",
                    ));
                }
            }
            (Tree::Bits, Layout::Bits { channels }) => {
                if FANOUT_SHIFT
                    .checked_mul(self.level)
                    .is_none_or(|min| self.node_shift < min)
                {
                    return Err(SummaryError::Invalid("bits node shift below 4 · level"));
                }
                if channels == 0 {
                    return Err(SummaryError::Invalid("a series has no channels"));
                }
                if self.latest_end != self.last_tick {
                    return Err(SummaryError::Invalid(
                        "latest end of a series not the last tick",
                    ));
                }
            }
            (Tree::Levels, Layout::Levels { .. }) => {
                if self.node_shift != 0 {
                    return Err(SummaryError::Invalid("node shift of a levels tree not 0"));
                }
            }
            _ => return Err(SummaryError::Invalid("layout of another tree")),
        }
        Ok(())
    }
}

/// Why a summary block can't be written or read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SummaryError {
    /// The buffer is shorter than the block ([summary_len]).
    Full { needed: usize },
    /// The block would be longer than [MAX_BLOCK_LEN].
    TooLong { len: usize },
    /// The head breaks a rule of the format, or the body is not as long as the head says.
    Invalid(&'static str),
    /// A series block's scale doesn't encode or decode.
    ScaleBytes(shrink_wrap::Error),
    /// A count, length or layout value of the block is over its cap or the block's length.
    Bound(BoundError),
    /// The bytes are not a summary block of this format: their header says so.
    NotSummary(NotSummary),
    /// Byte 44 names a tree this build doesn't know: a later writer's. The block is a block like any; only its nodes
    /// don't read.
    UnknownTree(u8),
}

/// What the header of bytes handed to [SummaryHead::read] holds instead of a summary block of this format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NotSummary {
    /// Bytes 0..4 are not [MAGIC].
    Magic,
    /// Byte 4: a version other than [VERSION].
    Version(u8),
    /// Byte 5: a block of another kind.
    Kind(BlockKind),
    /// Bytes 8..12 state a block length other than the bytes handed over.
    Length { stated: u32, bytes: usize },
}

impl core::fmt::Display for NotSummary {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Magic => write!(f, "no block magic"),
            Self::Version(v) => write!(f, "a block of version {v}, not {VERSION}"),
            Self::Kind(k) => write!(f, "a block of kind {}, not a summary", k.to_u8()),
            Self::Length { stated, bytes } => {
                write!(f, "a block of {stated} bytes handed over as {bytes}")
            }
        }
    }
}

impl core::fmt::Display for SummaryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Full { needed } => {
                write!(f, "the buffer is short: {needed} bytes needed")
            }
            Self::TooLong { len } => {
                write!(f, "a block of {len} bytes is over {MAX_BLOCK_LEN}")
            }
            Self::Invalid(what) => write!(f, "{what}"),
            Self::ScaleBytes(e) => write!(f, "scale bytes: {e}"),
            Self::Bound(e) => write!(f, "{e}"),
            Self::NotSummary(e) => write!(f, "not a summary block: {e}"),
            Self::UnknownTree(t) => write!(f, "a summary of tree {t}, unknown to this reader"),
        }
    }
}

impl core::error::Error for SummaryError {}

impl From<BoundError> for SummaryError {
    fn from(e: BoundError) -> Self {
        Self::Bound(e)
    }
}

/// The scale bytes of a block with `head`: empty for an event tree.
fn scale_bytes<'a>(
    head: &SummaryHead,
    buf: &'a mut [u8; SCALE_LEN_MAX],
) -> Result<&'a [u8], SummaryError> {
    match head.layout {
        Layout::Events(_) | Layout::Bits { .. } | Layout::Levels { .. } => Ok(&[]),
        Layout::Series { scale, .. } => scale.to_ww_bytes(buf).map_err(SummaryError::ScaleBytes),
    }
}

/// Write the track number `number` into the head of the summary block `block`; its block CRC is the caller's to
/// rewrite. False, with nothing written, when `block` is shorter than a head.
pub(crate) fn set_track_number(block: &mut [u8], number: TrackNum) -> bool {
    let Ok((h, _)) = HeadLayout::mut_from_prefix(block) else {
        return false;
    };
    h.track_number = U32::new(number.get());
    true
}

/// Bytes of a summary block with `head`.
pub fn summary_len(head: &SummaryHead) -> Result<usize, SummaryError> {
    let mut scale = [0u8; SCALE_LEN_MAX];
    let scale_len = scale_bytes(head, &mut scale)?.len();
    usize::try_from(head.node_count())
        .ok()
        .zip(head.node_len())
        .and_then(|(n, len)| n.checked_mul(len))
        .and_then(|n| n.checked_add(SUMMARY_MIN_LEN))
        .and_then(|n| n.checked_add(scale_len))
        .and_then(|n| n.checked_add(tile_len(&head.tile)))
        .ok_or(SummaryError::TooLong { len: usize::MAX })
}

/// Bytes of a block's tile after its scale: none for a series, else the axis count and a u32 coordinate per axis.
fn tile_len(tile: &TileCoords) -> usize {
    if tile.is_empty() {
        return 0;
    }
    // at most GRID_FIXED_AXES_MAX coordinates: 1 + 4 · 31 bytes
    tile.len().saturating_mul(4).saturating_add(1)
}

/// The tile of a block of kind [BlockKind::TileSummary] at the start of `rest` (the bytes after its scale) and the bytes after it.
fn read_tile(rest: &[u8]) -> Result<(TileCoords, &[u8]), SummaryError> {
    let axes = FromFile::new(
        *rest
            .first()
            .ok_or(SummaryError::Invalid("tile past the end"))?,
    )
    .at_most(GRID_FIXED_AXES_MAX)?;
    if axes == 0 {
        return Err(SummaryError::Invalid("a tile of no fixed axes"));
    }
    let (coords, body) = rest
        .get(1..)
        .and_then(|r| r.split_at_checked(axes.saturating_mul(4)))
        .ok_or(SummaryError::Invalid("tile past the end"))?;
    let mut out = [0u32; GRID_FIXED_AXES_MAX];
    for (d, c) in out
        .iter_mut()
        .zip(<[U32]>::ref_from_bytes(coords).unwrap_or_default())
    {
        *d = c.get();
    }
    let tile = out
        .get(..axes)
        .and_then(TileCoords::new)
        .ok_or(SummaryError::Invalid("tile past the end"))?;
    Ok((tile, body))
}

/// A head field past the block the writer sized: never, every offset is inside [SUMMARY_MIN_LEN].
const OWN_LAYOUT: SummaryError = SummaryError::Invalid("summary head past the block it sized");

/// Writes one summary block into a buffer: the head at [Self::new], the columns ([Self::body_mut]), the CRC at
/// [Self::finish].
pub struct SummaryWriter<'b> {
    /// Block header, summary head and scale
    head: &'b [u8],
    body: &'b mut [u8],
    crc: &'b mut [u8; CRC_LEN],
    len: usize,
    nodes: usize,
}

impl<'b> SummaryWriter<'b> {
    /// Write the header and head of a summary block with `head`, its body zero until filled in.
    pub fn new(
        buf: &'b mut [u8],
        id: crate::BlockId,
        head: &SummaryHead,
    ) -> Result<Self, SummaryError> {
        head.check()?;
        let len = summary_len(head)?;
        if len > MAX_BLOCK_LEN {
            return Err(SummaryError::TooLong { len });
        }
        let too_long = |_| SummaryError::TooLong { len };
        let nodes = usize::try_from(head.node_count()).map_err(too_long)?;
        let count = u32::try_from(nodes).map_err(too_long)?;
        let buf = buf
            .get_mut(..len)
            .ok_or(SummaryError::Full { needed: len })?;
        buf.fill(0);
        let kind = if head.tile.is_empty() {
            BlockKind::Summary
        } else {
            BlockKind::TileSummary
        };
        crate::put_header(buf, kind, len, count, id).ok_or(SummaryError::TooLong { len })?;
        let (element, described, fields, channels) = match head.layout {
            Layout::Events(f) => (0, [0; 4], f.bits(), 0),
            Layout::Series {
                element,
                channels,
                stats,
                ..
            } => {
                let (code, described) = element_bytes(&element);
                (code, described, stats.bits(), channels)
            }
            Layout::Bits { channels } => (Element::Bool.code(), [0; 4], BitFields::WORD, channels),
            Layout::Levels { .. } => (0, [0; 4], 0, 0),
        };
        let mut scale = [0u8; SCALE_LEN_MAX];
        let scale = scale_bytes(head, &mut scale)?;
        #[expect(
            clippy::map_err_ignore,
            reason = "a TryFromIntError says only that the number is out of range, which this error says"
        )]
        let scale_len = u16::try_from(scale.len()).map_err(|_| OWN_LAYOUT)?;
        let (h, _) = HeadLayout::mut_from_prefix(buf).ok().ok_or(OWN_LAYOUT)?;
        h.described = described;
        h.track_id = U64::new(head.track_id.get());
        h.track_number = U32::new(head.track_number.get());
        h.tree = head.tree.to_u8();
        h.level = head.level;
        h.node_shift = head.node_shift;
        h.element = element;
        h.fields = U16::new(fields);
        h.channels = U16::new(channels);
        h.scale_len = U16::new(scale_len);
        h.first_item = U64::new(head.first_item.get());
        h.items = U64::new(head.items);
        h.first_tick = I64::new(head.first_tick);
        h.last_tick = I64::new(head.last_tick);
        h.latest_end = I64::new(head.latest_end);
        let tile_at = SCALE_AT.checked_add(scale.len()).ok_or(OWN_LAYOUT)?;
        let body_at = tile_at
            .checked_add(tile_len(&head.tile))
            .ok_or(OWN_LAYOUT)?;
        let (head_bytes, rest) = buf.split_at_mut_checked(body_at).ok_or(OWN_LAYOUT)?;
        head_bytes
            .get_mut(SCALE_AT..tile_at)
            .ok_or(OWN_LAYOUT)?
            .copy_from_slice(scale);
        if let Some((axes, coords)) = head_bytes
            .get_mut(tile_at..)
            .and_then(|t| t.split_first_mut())
        {
            *axes = u8::try_from(head.tile.len()).map_err(|_e| OWN_LAYOUT)?;
            let coords = <[U32]>::mut_from_bytes(coords).map_err(|_e| OWN_LAYOUT)?;
            for (d, c) in coords.iter_mut().zip(head.tile.as_slice()) {
                *d = U32::new(*c);
            }
        }
        let (body, crc) = rest.split_last_chunk_mut::<CRC_LEN>().ok_or(OWN_LAYOUT)?;
        Ok(SummaryWriter {
            head: head_bytes,
            body,
            crc,
            len,
            nodes,
        })
    }

    /// The body: the columns back to back, in the order of the module docs.
    pub fn body_mut(&mut self) -> &mut [u8] {
        self.body
    }

    /// Nodes in the block.
    pub fn nodes(&self) -> usize {
        self.nodes
    }

    /// Write the CRC; returns the block's length.
    pub fn finish(self) -> usize {
        let mut crc = crate::CRC.digest();
        crc.update(self.head);
        crc.update(self.body);
        *self.crc = crc.finalize().to_le_bytes();
        self.len
    }
}

/// Whether `e` is an element a summary is kept in ([ElementDesc::summary_element]): valid, at most 2 parts, no byte
/// order, no zero.
fn summary_element_valid(e: &ElementDesc) -> bool {
    e.is_valid() && e.parts.0 <= 2 && !e.msb_first && e.zero.is_none()
}

/// Byte 47 and bytes 28..32 of a series head: a predefined element's code and zeros, or
/// [Element::DESCRIBED_CODE] and the element's bits, exponent bits, sign and parts.
fn element_bytes(e: &ElementDesc) -> (u8, [u8; 4]) {
    match e.element() {
        Some(p) => (p.code(), [0; 4]),
        None => (
            Element::DESCRIBED_CODE,
            [
                e.bits,
                e.exponent_bits,
                u8::from(e.signed),
                u8::try_from(e.parts.0).unwrap_or(u8::MAX),
            ],
        ),
    }
}

/// The element of a series head's byte 47 and bytes 28..32, as [element_bytes] writes them: a described element
/// must be one a summary is kept in and no predefined one, so every element has one encoding.
fn read_element(code: u8, described: [u8; 4]) -> Result<ElementDesc, SummaryError> {
    let unknown = SummaryError::Invalid("unknown element");
    if code != Element::DESCRIBED_CODE {
        return Element::from_code(code).map(ElementDesc::of).ok_or(unknown);
    }
    let [bits, exponent_bits, flags, parts] = described;
    let e = ElementDesc {
        bits,
        exponent_bits,
        signed: flags == 1,
        msb_first: false,
        parts: UNib32(u32::from(parts)),
        zero: None,
    };
    if flags > 1 || !summary_element_valid(&e) || e.element().is_some() {
        return Err(SummaryError::Invalid("a described element not as written"));
    }
    Ok(e)
}

/// The scale of a series block: a Magnitude that takes exactly its bytes, written the one way it is written.
fn read_scale(bytes: &[u8]) -> Result<Magnitude, SummaryError> {
    if bytes.is_empty() {
        return Err(SummaryError::Invalid("a series block without a scale"));
    }
    crate::series::read_scale(bytes).map_err(SummaryError::ScaleBytes)
}

#[cfg(test)]
mod head_tests;
