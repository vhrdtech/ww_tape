//! The blocks of a piece that hold no record and that good blocks after them name: an index block, a close and its summary. One
//! that doesn't read still says what the bytes were, so nothing else can lie there.

use alloc::collections::BTreeMap;

use super::{CloseBlock, Tail};
use crate::index::IndexBlock;
use crate::reader::wide;
use crate::{Block, BlockKind, block_len};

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
            self.0.extend(ix.prev().map(|at| (at, None)));
        } else if let Ok(c) = CloseBlock::read(&block) {
            let c = c.close();
            let indexes = c.checkpoint.into_iter().chain(c.final_index);
            self.0.extend(indexes.map(|at| (at, None)));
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
        self.0.get(&at).is_some_and(|stated| {
            let stated = stated.or_else(|| block_len(header).ok().map(wide));
            stated == Some(len)
        })
    }
}
