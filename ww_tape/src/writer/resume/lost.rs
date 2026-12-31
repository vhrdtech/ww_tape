//! A piece closed whole whose close record was lost afterwards: its tail still says that it was closed, where, and with
//! which content hash. A resume goes on behind that tail, the bytes lost left in place, as it does behind a whole close:
//! an append head from what the tail says, then a checkpoint, so a reader finds what follows the damage.
//!
//! Only this piece's own end counts. A tail must name the piece's ident and state its own place to the byte, which
//! neither one of a tape carried in an item does nor one moved. It ends the bytes, or the append head that names it
//! follows; an older close's tail has blocks after it, which are never passed over.

use alloc::vec;
use core::ops::Range;

use super::{JUNK_READ_MAX, TapeWriter, WriteError, sink_err, wide};
use crate::piece::{
    APPEND_HEAD_LEN, AppendHead, CloseBlock, ContentHash, PieceIdent, TAIL_LEN, Tail,
};
use crate::sink::TapeSink;
use crate::{Block, BlockId, BlockKind, FromFile, HEADER_LEN, MAGIC, MAX_BLOCK_LEN};

/// A close whose tail reads whole and the record itself doesn't, or wasn't reached.
#[derive(Copy, Clone, Debug)]
pub(super) struct LostClose {
    /// Where the bytes no reader took start: at the close record or before it
    pub(super) from: u64,
    pub(super) close_at: u64,
    pub(super) tail_at: u64,
    /// The content hash the tail states, which the close after it chains over
    pub(super) hash: ContentHash,
    /// The tail's block id: the session, and the seq of the last counted block before the close
    pub(super) id: BlockId,
    /// Whether the append head that names it follows
    pub(super) appended: bool,
}

impl LostClose {
    /// Where the tail ends.
    pub(super) fn end(&self) -> u64 {
        self.tail_at.saturating_add(wide(TAIL_LEN))
    }

    /// Where what is known to belong to it ends: its tail, or the append head after that.
    pub(super) fn known_end(&self) -> u64 {
        let head = if self.appended { APPEND_HEAD_LEN } else { 0 };
        self.end().saturating_add(wide(head))
    }

    /// Whether `at` lies in the bytes lost.
    pub(super) fn hides(&self, at: u64) -> bool {
        (self.from..self.tail_at).contains(&at)
    }

    /// Whether the good block `block` found in the bytes lost is the piece's: of one of its `sessions`, its seq neither
    /// before the last counted block's, whose next is `next_seq`, nor past the close's. A tape carried in an item
    /// leaves its blocks where the block holding it is damaged: of another session, or an older copy of this tape.
    pub(super) fn is_own(
        &self,
        block: &[u8],
        next_seq: u64,
        sessions: &alloc::collections::BTreeSet<u32>,
    ) -> bool {
        Block::read(block).is_ok_and(|b| {
            sessions.contains(&b.session.get())
                && b.seq >= next_seq.saturating_sub(1)
                && b.seq <= self.id.seq
        })
    }

    /// The close the tail at `at` in `src` ends, when that is a tail of the piece `ident` at its own place naming no
    /// next piece; `from` is where the bytes lost before it start.
    pub(super) fn at_tail<S: TapeSink>(
        src: &S,
        from: u64,
        at: u64,
        size: u64,
        ident: PieceIdent,
    ) -> Result<Option<Self>, WriteError<S::Error>> {
        let end = at.saturating_add(wide(TAIL_LEN));
        if end > size {
            return Ok(None);
        }
        let mut buf = [0u8; TAIL_LEN];
        src.read_at(at, &mut buf)
            .map_err(sink_err("reading back a tail"))?;
        let (Ok(block), Ok(tail)) = (Block::read(&buf), Tail::read(&buf)) else {
            return Ok(None);
        };
        let own = tail.ident == Some(ident)
            && tail.piece_len == end
            && tail.close_offset.checked_add(u64::from(tail.close_len)) == Some(at)
            && tail.next.is_none();
        if !own || !Self::agrees(src, &tail)? {
            return Ok(None);
        }
        let mut lost = Self {
            from: from.min(tail.close_offset),
            close_at: tail.close_offset,
            tail_at: at,
            hash: tail.hash,
            id: BlockId::new(block.session, block.seq),
            appended: false,
        };
        let mut head = [0u8; APPEND_HEAD_LEN];
        if lost.end().saturating_add(wide(APPEND_HEAD_LEN)) <= size {
            src.read_at(lost.end(), &mut head)
                .map_err(sink_err("reading back an append head"))?;
            lost.appended = Block::read(&head)
                .ok()
                .and_then(|b| AppendHead::read(&b).ok())
                .is_some_and(|h| h.follows(lost.close_at, at, &lost.hash));
        }
        Ok(Some(lost))
    }

    /// Whether the close record `tail` names doesn't read as a block, or reads and says what the tail says. One that
    /// reads and says something else, or is of a form this build doesn't take, is not lost: nothing goes on behind it.
    fn agrees<S: TapeSink>(src: &S, tail: &Tail) -> Result<bool, WriteError<S::Error>> {
        let Ok(len) = FromFile::new(tail.close_len).at_most(MAX_BLOCK_LEN) else {
            return Ok(false);
        };
        let mut buf = vec![0u8; len];
        src.read_at(tail.close_offset, &mut buf)
            .map_err(sink_err("reading back a close record"))?;
        let Ok(block) = Block::read(&buf) else {
            return Ok(true);
        };
        Ok(CloseBlock::read(&block).is_ok_and(|c| tail.ends(&c.close(), tail.close_offset)))
    }

    /// Look through `range` of `src`, bytes no reader took, for a tail [Self::at_tail] takes, `which` of them. Only a
    /// header that states a tail costs a read of its own.
    pub(super) fn find<S: TapeSink>(
        src: &S,
        range: Range<u64>,
        size: u64,
        ident: PieceIdent,
        which: Which,
    ) -> Result<Option<Self>, WriteError<S::Error>> {
        let mut at = range.start;
        let mut found = None;
        let mut window = super::window_of(range.end.saturating_sub(range.start));
        while range.end.saturating_sub(at) >= wide(HEADER_LEN) {
            let n = usize::try_from(range.end.saturating_sub(at))
                .map_or(window.len(), |left| left.min(window.len()));
            let w = window.get_mut(..n).unwrap_or_default();
            src.read_at(at, w)
                .map_err(sink_err("looking for the tail of a lost close"))?;
            for (i, header) in w.windows(HEADER_LEN).enumerate() {
                let tail =
                    header.starts_with(&MAGIC) && header.get(5) == Some(&BlockKind::Tail.to_u8());
                if !tail {
                    continue;
                }
                let place = at.saturating_add(wide(i));
                let Some(l) = Self::at_tail(src, range.start, place, size, ident)? else {
                    continue;
                };
                match which {
                    Which::Last => found = Some(l),
                    Which::Appended if l.appended => return Ok(Some(l)),
                    Which::Appended => {}
                }
            }
            // the next window starts at the first header this one doesn't hold whole
            at = at.saturating_add(wide(n.saturating_sub(HEADER_LEN - 1)));
        }
        Ok(found)
    }

    /// The lost close that ends the piece `ident` in `src`, whose blocks a reader took up to `end`: its tail lies in
    /// the last [JUNK_READ_MAX] bytes, only bytes of an append after it, or ends the blocks taken.
    pub(super) fn at_end<S: TapeSink>(
        src: &S,
        end: u64,
        size: u64,
        ident: PieceIdent,
    ) -> Result<Option<Self>, WriteError<S::Error>> {
        let near = end.max(size.saturating_sub(wide(JUNK_READ_MAX)));
        if let Some(l) = Self::find(src, near..size, size, ident, Which::Last)? {
            return Ok(Some(Self {
                from: end.min(l.close_at),
                ..l
            }));
        }
        // a walk that passes gaps takes the tail itself
        match end.checked_sub(wide(TAIL_LEN)) {
            Some(at) => Self::at_tail(src, at, at, size, ident),
            None => Ok(None),
        }
    }
}

/// Which tail [LostClose::find] gives.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Which {
    /// The last one
    Last,
    /// The first one an append head names
    Appended,
}

impl<S: TapeSink> TapeWriter<S> {
    /// The replay is at the tail of `lost`: what follows chains over the hash that tail states. `index` is the final
    /// index block that ends where the close record starts, which lists all before it; without one the next
    /// checkpoint points at the lost close, where a reader's walk back stops and scans, and the next final index
    /// lists every block found since the last close whose index reads.
    pub(super) fn closed_by_lost(&mut self, lost: &LostClose, index: Option<u64>) {
        self.closed_at = Some(crate::writer::ClosedAt {
            offset: lost.close_at,
            tail: lost.tail_at,
            hash: lost.hash,
        });
        // its rows are lost: the next close states every track's
        self.closed_rows = None;
        self.removed_added = false;
        let checkpoint = self.indexer.last_checkpoint();
        match index {
            Some(_) => self.indexer.closed(lost.close_at, index, checkpoint, true),
            None => self.indexer.broken_at(lost.close_at),
        }
        // seqs of blocks lost before the close are not given again
        let next = lost.id.seq.wrapping_add(1);
        if next != self.next_seq && lost.id.seq != self.next_seq.wrapping_sub(1) {
            self.next_seq = next;
        }
    }
}
