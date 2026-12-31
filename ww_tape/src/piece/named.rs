//! The blocks of a piece that hold no record and that good blocks after them name: an index block, a close and its summary. One
//! that doesn't read still says what the bytes were, so nothing else can lie there.

use alloc::collections::BTreeMap;

use super::{CloseBlock, Tail};
use crate::index::IndexBlock;
use crate::reader::wide;
use crate::{Block, BlockKind, HEADER_LEN, MAGIC, block_len};

/// Where the blocks named lie in the piece, and their lengths where the block naming them says it.
#[derive(Debug, Default)]
pub(crate) struct NamedBlocks(BTreeMap<u64, Option<u64>>);

impl NamedBlocks {
    /// Take what the good block `bytes` at `at` in the piece names: an index block the one before it, a close its index
    /// blocks and summary, a tail its close.
    pub(crate) fn saw(&mut self, at: u64, bytes: &[u8]) {
        let kind = bytes.get(5).copied().map(BlockKind::from_u8);
        if !matches!(
            kind,
            Some(BlockKind::Index | BlockKind::Close | BlockKind::Tail)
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
