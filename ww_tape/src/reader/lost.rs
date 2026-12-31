//! The stretches of a piece that none of its lists covers, each with how many counted blocks lie lost in it: blocks
//! carry the producer's count ([BlockId::seq](crate::BlockId)), so the good blocks around a stretch tell.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, since};
use crate::Block;
use crate::index::{BlockCount, is_structural};
use crate::piece::named::EndMarks;
use crate::piece::{Walked, walk_piece};

/// A stretch of a piece that no list of it covers and no scan read ([TapeReader::lost_stretches]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LostStretch {
    /// Where it starts in the byte source.
    pub start: u64,
    /// Its bytes.
    pub len: u64,
    /// The counted blocks missing between the good blocks around it: chunks, summaries and records of data. With 0
    /// it held index blocks, a close or puts alone. With another stretch right beside it, both count what the two
    /// lost. None when that can't be told: no good block on one side, or one of another session.
    pub blocks: Option<u64>,
}

impl<S: ByteSource> TapeReader<S> {
    /// The stretches of piece `i` that no list covers, ascending: those a scan passed over ([PieceInfo::gaps]), those
    /// missing in a damaged final index ([Self::index_loss]), and those a writer met and went on behind, which its
    /// close tells of. An unclosed piece's torn end is not among them ([PieceInfo::cut]).
    ///
    /// Ask it after a lookup, as [Self::index_loss]. It reads nothing for a piece without damage.
    pub fn lost_stretches(&self, i: usize) -> R<Vec<LostStretch>, S> {
        let p = self.piece(i)?;
        let to = p.close_offset.unwrap_or(since(p.end, p.start));
        self.uncovered(p, 0..to)?;
        let mut all: Vec<(u64, u64)> = p
            .gaps
            .iter()
            .chain(p.index_gaps())
            .chain(p.unlisted())
            .copied()
            .collect();
        if all.is_empty() {
            return Ok(Vec::new());
        }
        all.sort_unstable();
        all.dedup();
        let mut offsets: Vec<u64> = self.entries_in(p)?.iter().map(|e| e.offset).collect();
        offsets.sort_unstable();
        offsets.dedup();
        let mut out = Vec::with_capacity(all.len());
        for (start, len) in all {
            let blocks = self.blocks_lost(p, &offsets, (since(start, p.start), len))?;
            out.push(LostStretch { start, len, blocks });
        }
        Ok(out)
    }

    /// The counted blocks missing around the stretch `at` (offset in `p` and length), whose listed blocks start at
    /// `offsets`.
    fn blocks_lost(
        &self,
        p: &PieceInfo,
        offsets: &[u64],
        (at, len): (u64, u64),
    ) -> R<Option<u64>, S> {
        let before = offsets
            .get(..offsets.partition_point(|o| *o < at))
            .and_then(<[u64]>::last);
        let Some(before) = before
            .map(|o| self.counted_at(p, *o))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let end = at.saturating_add(len);
        let next = offsets.get(offsets.partition_point(|o| *o < end)).copied();
        let close = p.close_offset.filter(|c| *c >= end);
        let to = next.into_iter().chain(close).min();
        // no list names the blocks right behind: an index block, the tail of a lost close, an append head
        let after = match self.good_behind(p, end..to.unwrap_or(since(p.end, p.start)))? {
            Some(c) => Some(c),
            None => to.map(|o| self.counted_at(p, o)).transpose()?.flatten(),
        };
        let Some(after) = after else {
            return Ok(None);
        };
        Ok(before.missing_to(&after))
    }

    /// Where the last stretch of closed piece `i` that no list covers and that held blocks of data ends, from the piece's
    /// start: numbers of items may lie lost before there. None without one. Blocks a list names are none lost, whether
    /// they read or not. Of the stretches that may have held some, those count that held an end of the piece
    /// ([EndMarks::held_end]), or all where a row of the close is marked incomplete.
    pub(crate) fn items_lost_to(&self, i: usize) -> R<Option<u64>, S> {
        let p = self.piece(i)?;
        let stretches = match self.lost_stretches(i) {
            Ok(s) => s,
            Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
            // what the index covers is not known
            Err(_) => return Ok(p.close_offset),
        };
        if stretches.is_empty() {
            return Ok(None);
        }
        // each block listed, and whether its producer counted it
        let listed: BTreeMap<u64, bool> = self
            .entries_in(p)?
            .iter()
            .map(|e| (e.offset, !is_structural(e.kind) && !e.repeat))
            .collect();
        let marked = (p.close.iter()).any(|(_, rows)| rows.iter().any(|r| r.incomplete));
        for s in stretches.iter().rev() {
            let at = since(s.start, p.start);
            let end = at.saturating_add(s.len);
            if self.unlisted_around(p, &listed, at..end)? == Some(0) {
                continue;
            }
            // the writer that met an end lost says of every track it knew that its row counts too few
            if marked || self.end_marks(p)?.held_end(&(at..end)) {
                return Ok(Some(end));
            }
        }
        Ok(None)
    }

    /// The ends of `p`, from the good blocks its index doesn't list.
    fn end_marks(&self, p: &PieceInfo) -> R<EndMarks, S> {
        let to = p.close_offset.unwrap_or(since(p.end, p.start));
        let mut marks = EndMarks::default();
        for hole in super::unlisted::holes(&self.entries_in(p)?, to) {
            let mut at = p.start.saturating_add(hole.start);
            walk_piece(
                at,
                p.start.saturating_add(hole.end).min(p.end),
                |from, buf| self.src.read_at(from, buf),
                |step| {
                    let len = match step {
                        Walked::Block(b) => {
                            marks.saw(since(at, p.start), b);
                            b.len()
                        }
                        Walked::Raw(r) => r.len(),
                    };
                    at = at.saturating_add(crate::reader::wide(len));
                },
            )
            .map_err(ReadError::Source)?;
        }
        Ok(marks)
    }

    /// The counted blocks missing around `hole` of `p` that `listed` doesn't name; None when that can't be told.
    fn unlisted_around(
        &self,
        p: &PieceInfo,
        listed: &BTreeMap<u64, bool>,
        hole: Range<u64>,
    ) -> R<Option<u64>, S> {
        let mut known = 0u64;
        let mut before = None;
        for (at, counted) in listed.range(..hole.start).rev() {
            before = self.counted_at(p, *at)?;
            if before.is_some() {
                break;
            }
            known = known.saturating_add(u64::from(*counted));
        }
        let mut after = None;
        let mut from = hole.end;
        let close = p.close_offset.filter(|c| *c >= hole.end);
        let next = listed
            .range(hole.end..)
            .map(|(at, counted)| (*at, *counted));
        for (at, counted) in next.chain(close.map(|c| (c, false))) {
            after = match self.good_behind(p, from..at)? {
                Some(c) => Some(c),
                None => self.counted_at(p, at)?,
            };
            if after.is_some() {
                break;
            }
            known = known.saturating_add(u64::from(counted));
            from = at.saturating_add(1);
        }
        let missing = before.zip(after).and_then(|(b, a)| b.missing_to(&a));
        Ok(missing.map(|n| n.saturating_sub(known)))
    }

    /// What the first good block in `range` of `p` says of the count; None where none is.
    fn good_behind(&self, p: &PieceInfo, range: Range<u64>) -> R<Option<BlockCount>, S> {
        let abs = |off: u64| p.start.saturating_add(off).min(p.end);
        let mut first = None;
        walk_piece(
            abs(range.start),
            abs(range.end),
            |from, buf| self.src.read_at(from, buf),
            |step| {
                if first.is_none()
                    && let Walked::Block(bytes) = step
                    && let Ok(b) = Block::read(bytes)
                {
                    first = Some(BlockCount::of(&b));
                }
            },
        )
        .map_err(ReadError::Source)?;
        Ok(first)
    }

    /// What the good block at `offset` of `p` says of the count; None where none is.
    fn counted_at(&self, p: &PieceInfo, offset: u64) -> R<Option<BlockCount>, S> {
        let block = self.good_block(p.start.saturating_add(offset), p.end)?;
        Ok(block.ok().map(|(b, _)| BlockCount::of(&b.block())))
    }
}
