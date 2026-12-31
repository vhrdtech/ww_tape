//! The blocks of a piece that hold no record and that good blocks after them name: an index block, a close and its summary. One
//! that doesn't read still says what the bytes were, so nothing else can lie there.

use alloc::collections::{BTreeMap, BTreeSet};
use core::ops::Range;

use super::{AppendHead, CloseBlock, TAIL_LEN, Tail};
use crate::index::{IndexBlock, IndexKind};
use crate::reader::wide;
use crate::{Block, BlockKind, HEADER_LEN, MAGIC, block_len};

/// Where the blocks named lie in the piece, and their lengths where the block naming them says it.
#[derive(Debug, Default)]
pub(crate) struct NamedBlocks(BTreeMap<u64, Option<u64>>);

impl NamedBlocks {
    /// Take what the good block `bytes` at `at` in the piece names: an index block the one before it, a close its index
    /// blocks and summary, a tail its close, an append head its close and tail.
    pub(crate) fn saw(&mut self, at: u64, bytes: &[u8]) {
        let kind = bytes.get(5).copied().map(BlockKind::from_u8);
        if !matches!(
            kind,
            Some(BlockKind::Index | BlockKind::Close | BlockKind::Tail | BlockKind::AppendHead)
        ) {
            return;
        }
        let Ok(block) = Block::read(bytes) else {
            return;
        };
        if let Ok(ix) = IndexBlock::read(&block) {
            // at the lost close before it, whose length its tail states
            if let Some(at) = ix.prev() {
                self.0.entry(at).or_insert(None);
            }
        } else if let Ok(c) = CloseBlock::read(&block) {
            let c = c.close();
            let indexes = c.checkpoint.into_iter().chain(c.final_index);
            for at in indexes {
                self.0.entry(at).or_insert(None);
            }
            let summary = c.summary.map(|(at, len)| (at, Some(u64::from(len))));
            self.0.extend(summary);
        } else if let Ok(t) = Tail::read(bytes)
            && at.checked_add(wide(bytes.len())) == Some(t.piece_len)
        {
            // a tail elsewhere is another tape's, carried in an item
            self.0.insert(t.close_offset, Some(u64::from(t.close_len)));
        } else if let Ok(h) = AppendHead::read(&block)
            && h.tail_offset.checked_add(wide(TAIL_LEN)) == Some(at)
            && let Some(len) = h.tail_offset.checked_sub(h.close_offset)
        {
            self.0.insert(h.close_offset, Some(len));
            self.0.insert(h.tail_offset, Some(wide(TAIL_LEN)));
        }
    }

    /// Whether the `len` bytes at `at` in the piece, which don't read as a block and start with `header`, are one block
    /// named and no more.
    pub(crate) fn explains(&self, at: u64, len: u64, header: &[u8]) -> bool {
        self.stated(at, header) == Some(len)
    }

    /// Whether a block named with its length ends at `at`: before a tail, the close it names.
    pub(crate) fn names_to(&self, at: u64) -> bool {
        self.0
            .range(..at)
            .next_back()
            .is_some_and(|(start, len)| len.and_then(|len| start.checked_add(len)) == Some(at))
    }

    /// The length of the block named at `at`, which starts with `header`; None where none is named.
    fn stated(&self, at: u64, header: &[u8]) -> Option<u64> {
        let stated = *self.0.get(&at)?;
        stated.or_else(|| block_len(header).ok().map(wide))
    }

    /// Whether the bytes `gap` of the piece, which start where a block ends, are index blocks, closes and their summaries
    /// alone, one after another to the end: the last one named, those before it named or known by the header `read`
    /// gives. They held no record then.
    pub(crate) fn explains_all<E>(
        &self,
        gap: core::ops::Range<u64>,
        mut read: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut at = gap.start;
        let mut named = false;
        while gap.end.saturating_sub(at) >= wide(HEADER_LEN) {
            let mut header = [0u8; HEADER_LEN];
            read(at, &mut header)?;
            let stated = self.stated(at, &header);
            named = stated.is_some();
            let is_listing = header.starts_with(&MAGIC)
                && header.get(5).is_some_and(|k| {
                    matches!(
                        BlockKind::from_u8(*k),
                        BlockKind::Index | BlockKind::CloseSummary
                    )
                });
            let by_header = || block_len(&header).ok().map(wide).filter(|_| is_listing);
            let Some(len) = stated.or_else(by_header).filter(|len| *len > 0) else {
                return Ok(false);
            };
            at = at.saturating_add(len);
        }
        Ok(named && at == gap.end)
    }
}

/// The blocks that end a piece or go on after an end of it, as a walk in file order meets them: which damage between
/// them held an end.
#[derive(Default)]
pub(crate) struct EndMarks {
    /// Where the good blocks that end the piece end, each with the start of the run of such blocks it lies in
    ending: BTreeMap<u64, u64>,
    /// The tails and append heads
    after: BTreeSet<u64>,
    /// The index blocks, each with the one it points back at
    indexes: BTreeMap<u64, Option<u64>>,
    /// The close records named by the ones after them
    closes: BTreeSet<u64>,
}

impl EndMarks {
    /// Take the good block `bytes` at `at` of the piece; one that states another place is none of the piece's.
    pub(crate) fn saw(&mut self, at: u64, bytes: &[u8]) {
        let kind = bytes.get(5).copied().map(BlockKind::from_u8);
        if !matches!(
            kind,
            Some(BlockKind::Index | BlockKind::Close | BlockKind::Tail | BlockKind::AppendHead)
        ) {
            return;
        }
        let Ok(block) = Block::read(bytes) else {
            return;
        };
        let end = at.saturating_add(wide(bytes.len()));
        let mut ends = false;
        if let Ok(ix) = IndexBlock::read(&block) {
            if ix.self_offset() == at {
                self.indexes.insert(at, ix.prev());
                ends = ix.kind() == IndexKind::Final;
            }
        } else if let Ok(c) = CloseBlock::read(&block) {
            self.closes.extend(c.close().prev);
            ends = true;
        } else if Tail::read(bytes).is_ok_and(|t| t.piece_len == end) {
            self.after.insert(at);
            ends = true;
        } else if AppendHead::read(&block)
            .is_ok_and(|h| h.tail_offset.checked_add(wide(TAIL_LEN)) == Some(at))
        {
            self.after.insert(at);
        }
        if ends {
            let run = self.ending.get(&at).copied().unwrap_or(at);
            self.ending.insert(end, run);
        }
    }

    /// Whether the damage `range` held an end of the piece or a part of one: a tail or an append head follows it, a later
    /// close names one in it, or it follows an end the next index block points back at. Not so what a crash tore after
    /// an append head or a block of data, nor a checkpoint damaged.
    pub(crate) fn held_end(&self, range: &Range<u64>) -> bool {
        let next = || self.indexes.range(range.end..).next();
        self.after.contains(&range.end)
            || self.closes.range(range.clone()).next().is_some()
            || self.ending.get(&range.start).is_some_and(|run| {
                next().is_some_and(|(_, prev)| prev.is_some_and(|p| (*run..range.end).contains(&p)))
            })
    }
}
