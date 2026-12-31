//! The summary blocks a resume kept of the piece it goes on in ([Kept]): which of the blocks a rebuilt tree gives are in
//! the piece already, where its writer ended a tree, and how many nodes that writer put in a block.

use std::collections::BTreeSet;

use ww_tape::{Block, ItemNum, TileCoords, TrackId, TrackNum};
use ww_tape_summary::LEVEL_MAX;

/// A tree's track and tile: a series and an events track have one tree, a grid one per tile.
pub(crate) type Key = (TrackNum, TileCoords);

/// A summary block by what it covers: its track, tile, level and items. A piece holds one block of each.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Covers {
    number: TrackNum,
    tile: TileCoords,
    level: u8,
    first_item: u64,
    count: u64,
    track_id: TrackId,
    /// The block's tree is a series': else an event tree
    series: bool,
    /// A node holds `2^node_shift` items
    node_shift: u8,
}

impl Covers {
    fn of_block(block: &[u8]) -> Option<Self> {
        let h = Block::read(block).ok()?.summary_head()?;
        // a levels track's summaries are of no tree here
        if h.tree == ww_tape_summary::Tree::Levels {
            return None;
        }
        Some(Self {
            number: h.track_number,
            tile: h.tile,
            level: h.level,
            first_item: h.first_item.get(),
            count: h.items,
            track_id: h.track_id,
            series: h.tree == ww_tape_summary::Tree::Series,
            node_shift: h.node_shift,
        })
    }

    /// One past the last item.
    fn end(&self) -> Option<u64> {
        self.first_item.checked_add(self.count)
    }

    /// The block sizes, a bit per power of two of nodes, of which a tree gives this block: it lies within one
    /// batch, and ends it unless its last node is partial (the tree ended there).
    fn block_sizes(&self) -> Option<u64> {
        let last_item = self.end()?.checked_sub(1)?;
        let shift = u32::from(self.node_shift);
        let first = self.first_item.checked_shr(shift)?;
        let last = last_item.checked_shr(shift)?;
        let after = last.checked_add(1)?;
        let is_partial = self.end()? < after.checked_shl(shift)?;
        let fits = |power: &u32| {
            first.checked_shr(*power) == last.checked_shr(*power)
                && (is_partial || after.trailing_zeros() >= *power)
        };
        Some(
            (0..u64::BITS)
                .filter(fits)
                .fold(0, |sizes, power| sizes | 1u64.rotate_left(power)),
        )
    }
}

/// The blocks a resume kept, those the rebuilt trees gave again taken out.
#[derive(Default)]
pub(crate) struct Kept(BTreeSet<Covers>);

impl Kept {
    /// Note `block`, read back from the piece; nothing for one that is no summary block.
    pub(crate) fn note(&mut self, block: &[u8]) {
        self.0.extend(Covers::of_block(block));
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The trees with a block here.
    pub(crate) fn keys(&self) -> BTreeSet<Key> {
        self.0.iter().map(|c| (c.number, c.tile)).collect()
    }

    /// Take out the block that covers what `block` does: whether there was one.
    pub(crate) fn take(&mut self, block: &[u8]) -> bool {
        !self.0.is_empty() && Covers::of_block(block).is_some_and(|c| self.0.remove(&c))
    }

    /// The blocks of `level` of the tree `key` from item `from` on, in item order.
    fn level(&self, key: Key, level: u8, from: u64) -> impl Iterator<Item = &Covers> {
        let start = Covers {
            number: key.0,
            tile: key.1,
            level,
            first_item: from,
            count: 0,
            track_id: TrackId(0),
            series: false,
            node_shift: 0,
        };
        self.0
            .range(start..)
            .take_while(move |c| (c.number, c.tile) == key && c.level == level)
    }

    /// Whether the writer before ended the tree `key` before item `next`, the rebuilt tree having taken every item
    /// before it. A block is placed once the tree gave it, so one that ends here and was not given again is of the
    /// end of a tree.
    pub(crate) fn is_ended(&self, key: Key, next: ItemNum) -> bool {
        (0..=LEVEL_MAX).any(|level| {
            self.level(key, level, 0)
                .next()
                .is_some_and(|c| c.end() == Some(next.get()))
        })
    }

    /// Nodes per block of `level` of the tree `key` that starts at item `first`, as the writer before cut them;
    /// None when the piece kept no block of the level. Where the blocks leave it open: `asked`, a power of two, else
    /// the most below it, else the least.
    pub(crate) fn block_nodes(
        &self,
        key: Key,
        level: u8,
        first: ItemNum,
        asked: u64,
    ) -> Option<u64> {
        let mut next = first.get();
        let mut sizes = u64::MAX;
        for c in self.level(key, level, first.get()) {
            // a later tree's blocks need not go on from this one's, or in its size
            let both = c.block_sizes().map_or(0, |s| s & sizes);
            if c.first_item != next || both == 0 {
                break;
            }
            sizes = both;
            next = c.end()?;
        }
        if next == first.get() {
            return None;
        }
        // the sizes up to the one asked for: its bit and those below it
        let below = sizes & (asked | asked.wrapping_sub(1));
        match below.checked_ilog2() {
            Some(power) => 1u64.checked_shl(power),
            None => 1u64.checked_shl(sizes.trailing_zeros()),
        }
    }
}
