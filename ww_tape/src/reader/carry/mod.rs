//! Where the carry of a piece ends: the blocks a cut puts right after the piece head, before the first call's own.
//!
//! A carry is blocks of puts marked [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT), none of a group
//! ([FLAG_GROUP](crate::FLAG_GROUP)): the blocks of the first call's group are marked with next too, and hold newer
//! records. Puts of the first call that aren't in a group look like carried ones and count as such, so a record in the
//! carry may be the piece's own.
//!
//! No index says where it ends, so a walk from the head reads and checks its blocks. A head may have thousands of rows,
//! each asking whether its definition lies in the carry. One [Carry] answers them all: it goes on from where it
//! stopped, and no block is read twice. It borrows the reader, whose pieces stay as the open found them, so its end
//! can't go stale. It is made for one question and dropped with the answer, so a piece that grows is walked again.

use super::{ByteSource, PieceInfo, R, TapeReader};
use crate::{Block, BlockKind};

/// The walk over the blocks right after a piece's head that `takes` takes, as far as it was asked to go.
struct HeadRun<'r, S, F> {
    reader: &'r TapeReader<S>,
    piece: &'r PieceInfo,
    takes: F,
    /// The next block to read, as an offset in the source
    at: u64,
    /// Where the run ends, as an offset in the piece, once a block said so
    end: Option<u64>,
}

impl<S: ByteSource, F: Fn(&Block<'_>) -> bool> HeadRun<'_, S, F> {
    /// Where the run ends, as an offset in the piece: its first block past the head it doesn't take, or the piece's
    /// end. 0 when the piece doesn't start with its head, `u64::MAX` past a block on the way that doesn't read.
    ///
    /// The walk reads no block that starts past `limit`: a run that goes on there ends somewhere past `limit`, and an
    /// offset past it is given.
    fn end(&mut self, limit: u64) -> R<u64, S> {
        let start = self.piece.start;
        let target = start.saturating_add(limit);
        while self.end.is_none() && self.at <= target && self.at < self.piece.end {
            let read = self.reader.good_block(self.at, self.piece.end)?;
            let Ok((b, end)) = read else {
                self.end = Some(u64::MAX);
                break;
            };
            let b = b.block();
            if self.at == start {
                if b.kind != BlockKind::PieceHead {
                    self.end = Some(0);
                    break;
                }
            } else if !(self.takes)(&b) {
                self.end = Some(self.at.saturating_sub(start));
                break;
            }
            self.at = end;
        }
        Ok(self.end.unwrap_or(self.at.saturating_sub(start)))
    }
}

/// Whether `b` may be a block of a carry, see the [module docs](self).
fn is_carried(b: &Block<'_>) -> bool {
    b.kind.holds_records()
        && b.flags & (crate::FLAG_WITH_NEXT | crate::FLAG_GROUP) == crate::FLAG_WITH_NEXT
}

/// The carry of one piece, walked once however often it is asked, see the [module docs](self).
pub(crate) struct Carry<'r, S> {
    /// The piece's place among the reader's
    i: usize,
    run: HeadRun<'r, S, fn(&Block<'_>) -> bool>,
}

impl<'r, S: ByteSource> Carry<'r, S> {
    /// The reader the carry is read with.
    pub(crate) fn reader(&self) -> &'r TapeReader<S> {
        self.run.reader
    }

    /// The piece whose carry this is, by its place among the reader's.
    pub(crate) fn piece(&self) -> usize {
        self.i
    }

    /// Whether the block at `offset` in the piece lies in its carry. A block on the way that doesn't read counts the
    /// record as carried. The walk reads the blocks up to `offset` alone.
    pub(super) fn holds(&mut self, offset: u64) -> R<bool, S> {
        Ok(offset < self.run.end(offset)?)
    }

    /// Where the carry ends, as an offset in the piece: its first block past the head that no cut writes there, or the
    /// piece's end. 0 when the piece doesn't start with its head, `u64::MAX` past a block on the way that doesn't read.
    pub(crate) fn end(&mut self) -> R<u64, S> {
        self.run.end(u64::MAX)
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// The carry of piece `i`, nothing of it read yet.
    pub(crate) fn carry(&self, i: usize) -> R<Carry<'_, S>, S> {
        let takes: fn(&Block<'_>) -> bool = is_carried;
        let run = self.head_run(i, takes)?;
        Ok(Carry { i, run })
    }

    /// Whether piece `i`, unclosed, holds nothing a resume keeps but its head: every block after it belongs with a next
    /// one that isn't there or doesn't read, its carry among them, or is of a close a crash tore.
    pub(crate) fn is_head_alone(&self, i: usize) -> R<bool, S> {
        let mut run = self.head_run(i, |b: &Block<'_>| {
            b.flags & crate::FLAG_WITH_NEXT != 0 || crate::index::is_structural(b.kind)
        })?;
        let p = run.piece;
        Ok(run.end(u64::MAX)? >= p.end.saturating_sub(p.start))
    }

    /// The blocks right after piece `i`'s head that `takes` takes, nothing of them read yet.
    fn head_run<F: Fn(&Block<'_>) -> bool>(&self, i: usize, takes: F) -> R<HeadRun<'_, S, F>, S> {
        let piece = self.piece(i)?;
        Ok(HeadRun {
            reader: self,
            piece,
            takes,
            at: piece.start,
            end: None,
        })
    }
}

#[cfg(test)]
mod tests;
