//! The summary blocks a resume kept of the piece it goes on in ([Kept]): which of the blocks a rebuilt tree gives are in
//! the piece already, and where its writer ended a tree.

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
}

impl Covers {
    fn of_block(block: &[u8]) -> Option<Self> {
        let h = Block::read(block).ok()?.summary_head()?;
        Some(Self {
            number: h.track_number,
            tile: h.tile,
            level: h.level,
            first_item: h.first_item.get(),
            count: h.items,
            track_id: h.track_id,
            series: h.tree == ww_tape_summary::Tree::Series,
        })
    }

    /// One past the last item.
    fn end(&self) -> Option<u64> {
        self.first_item.checked_add(self.count)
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

    /// The blocks of `level` of the tree `key`, in item order.
    fn level(&self, key: Key, level: u8) -> impl Iterator<Item = &Covers> {
        let start = Covers {
            number: key.0,
            tile: key.1,
            level,
            first_item: 0,
            count: 0,
            track_id: TrackId(0),
            series: false,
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
            self.level(key, level)
                .next()
                .is_some_and(|c| c.end() == Some(next.get()))
        })
    }
}
