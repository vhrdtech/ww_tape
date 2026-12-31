//! Blocks of a levels track that a writer from before that track kind listed under no track.
//!
//! Such a writer keeps blocks of a kind it doesn't know when it goes on with a piece, but its index names no track for
//! them. The blocks are whole and their heads say what they hold, so a lookup that meets such an entry takes the
//! piece's entries as the heads give them.

use alloc::vec::Vec;

use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, in_piece};
use crate::chunk::ChunkHead;
use crate::index::{IndexBlock, IndexEntry};
use crate::summary::Tree;
use crate::{Block, BlockKind, CHUNK_HEAD_PREFIX, TrackId};

/// Whether `e` lists a block of a levels track without its track.
pub(crate) fn is_relisted(e: &IndexEntry) -> bool {
    let levels = match e.kind {
        BlockKind::Levels => true,
        BlockKind::Summary => e.tree == Tree::Levels.to_u8(),
        _ => false,
    };
    levels && e.track_id == TrackId::new(0) && e.number == 0
}

impl PieceInfo {
    /// The piece's entries with the relisted ones named by their heads, once a lookup met one.
    pub(super) fn relisted(&self) -> Option<&[IndexEntry]> {
        self.relisted.0.get()?.as_deref()
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// Look once whether an entry of piece `p` lists a block of a levels track without its track, and if so keep the
    /// piece's entries with those named by the blocks' heads. A head that doesn't read leaves its entry as it is.
    pub(super) fn relist(&self, p: &PieceInfo) -> R<(), S> {
        if p.relisted.0.get().is_some() {
            return Ok(());
        }
        let mut entries = match p.held() {
            Some(held) if held.iter().any(is_relisted) => held.to_vec(),
            None if self.lists_unnamed(p)? => {
                let mut out = Vec::new();
                match self.for_final(p, |ix| out.extend(ix.entries())) {
                    Ok(()) => out,
                    Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
                    // the lookup itself meets what is wrong, and finds the entries without that index where it can
                    Err(_) => return Ok(()),
                }
            }
            _ => {
                let _held = p.relisted.0.set(None);
                return Ok(());
            }
        };
        self.name_relisted(p, &mut entries)?;
        // another lookup may have put the same there meanwhile
        let _held = p.relisted.0.set(Some(entries));
        Ok(())
    }

    /// Name those of `entries`, of piece `p`, that list a block of a levels track without its track by the block's head.
    pub(super) fn name_relisted(&self, p: &PieceInfo, entries: &mut [IndexEntry]) -> R<(), S> {
        for e in entries.iter_mut().filter(|e| is_relisted(e)) {
            if let Some(named) = self.named_by_head(p, e)? {
                *e = named;
            }
        }
        Ok(())
    }

    /// Whether a final index head of closed piece `p` has a list of blocks of a levels track under no track.
    pub(crate) fn lists_unnamed(&self, p: &PieceInfo) -> R<bool, S> {
        let heads = match self.final_chain(p) {
            Ok(heads) => heads,
            Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
            // a lookup that needs this index says what is wrong with it
            Err(_) => return Ok(false),
        };
        Ok(heads.iter().any(|(_, head)| {
            IndexBlock::read_head(head).is_ok_and(|ix| {
                ix.track_lists(TrackId::new(0)).any(|l| {
                    l.key.kind == BlockKind::Levels
                        || (l.key.kind == BlockKind::Summary && l.key.tree == Tree::Levels.to_u8())
                })
            })
        }))
    }

    /// The entry of the block `e` names in piece `p` as its head gives it; None where that doesn't read.
    fn named_by_head(&self, p: &PieceInfo, e: &IndexEntry) -> R<Option<IndexEntry>, S> {
        let Ok(len) = usize::try_from(e.len) else {
            return Ok(None);
        };
        let Ok(at) = in_piece::<S::Error>(p, e.offset, len) else {
            return Ok(None);
        };
        if e.kind == BlockKind::Summary {
            let bytes = self.read(at, len)?;
            return Ok(Block::read(&bytes)
                .ok()
                .and_then(|b| IndexEntry::of_block(e.offset, &b))
                .filter(|named| !is_relisted(named)));
        }
        let prefix = self.read(at, CHUNK_HEAD_PREFIX.min(len))?;
        let head_len = match ChunkHead::head_len(&prefix) {
            Ok(n) if n <= len => n,
            _ => return Ok(None),
        };
        let bytes = self.read(at, head_len)?;
        Ok(ChunkHead::read_head(&bytes)
            .ok()
            .and_then(|head| IndexEntry::of_chunk(e.offset, len, &head)))
    }
}
