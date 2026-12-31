//! What a closed piece's index leaves out because its writer couldn't read it: a resume over damage lists the blocks it
//! finds and goes on, and its close says only that there were such bytes
//! ([Close::unlisted_keys_unknown](crate::piece::Close::unlisted_keys_unknown)). A lookup finds the stretches there, so an
//! older record is never told as the newest where a newer one may have lain.

use alloc::vec::Vec;
use core::cell::RefCell;
use core::ops::Range;

use super::{ByteSource, Found, PieceInfo, R, ReadError, TapeReader, since, wide};
use crate::piece::named::NamedBlocks;
use crate::piece::{Walked, walk_piece};
use crate::sink::TapeSink;
use crate::writer::resume::torn_and_padded;
use crate::{HEADER_LEN, Medium};

impl PieceInfo {
    /// The stretches of the piece its writer couldn't read, as [Self::gaps] gives a scan's, once a lookup looked for
    /// them ([TapeReader::uncovered]).
    pub(super) fn unlisted(&self) -> &[(u64, u64)] {
        self.unlisted.0.get().map_or(&[], Vec::as_slice)
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// The stretches of `stretch` (offsets in piece `p`) no lookup sees: those `p`'s index doesn't cover
    /// ([super::state::uncovered]), among them what its writer couldn't read, looked for once and only where its close
    /// says there is such, and the bytes past it that no piece holds ([Self::blank_past]).
    pub(super) fn uncovered(&self, p: &PieceInfo, stretch: Range<u64>) -> R<Vec<Range<u64>>, S> {
        if p.unlisted.0.get().is_none() {
            let found = self.find_unlisted(p)?;
            // another lookup may have put the same there meanwhile
            let _held = p.unlisted.0.set(found);
        }
        let to_end = stretch.end == u64::MAX;
        let from = stretch.start;
        let mut out = super::state::uncovered(p, stretch);
        if to_end && let Some(past) = self.blank_past(p)? {
            out.push(past.start.max(from)..past.end);
        }
        Ok(out)
    }

    /// The bytes of a file past the end of `p` that no piece holds and no scan stopped at ([PieceInfo::cut]): blank
    /// ones. No writer reserves room in a file, so bytes written there are gone: a sector lost, or a power cut before
    /// they reached the disk. None on a raw medium, blank past its data.
    ///
    /// A file may show its new length before its new bytes. Where the first of them has come since the reader opened,
    /// a writer is at work, and the reader sees the piece as it was before that write.
    fn blank_past(&self, p: &PieceInfo) -> R<Option<Range<u64>>, S> {
        if self.medium == Medium::Raw || p.cut.is_some() {
            return Ok(None);
        }
        let next = self.pieces.partition_point(|n| n.start <= p.start);
        let next = self.pieces.get(next).map(|n| n.start);
        if p.end >= next.unwrap_or(self.len) {
            return Ok(None);
        }
        let written_now = || Ok(!self.read(p.end, 1)?.iter().all(|b| crate::is_blank(*b)));
        if next.is_none() && written_now()? {
            return Ok(None);
        }
        Ok(Some(since(p.end, p.start)..u64::MAX))
    }

    /// The stretches of `p` up to its close that neither the index lists nor a good block explains, where that close says
    /// its writer met bytes it couldn't read. Not among them: a block named by a good one after it, which holds no
    /// record, and a torn end with its pad, which was never part of the piece.
    fn find_unlisted(&self, p: &PieceInfo) -> R<Vec<(u64, u64)>, S> {
        let to = match (&p.close, p.close_offset, p.found) {
            // a scan tells what it passed itself
            (_, _, Found::Scan { .. }) => return Ok(Vec::new()),
            (Some((close, _)), Some(at), _) if close.unlisted_keys_unknown => at,
            _ => return Ok(Vec::new()),
        };
        let entries = match self.entries_in(p) {
            Ok(entries) => entries,
            Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
            // the lookup answers from the part of the index it needs; what the rest lists is not known, so nothing is
            // covered for sure
            Err(_) => return Ok(alloc::vec![(p.start, to)]),
        };
        let mut named = NamedBlocks::default();
        let mut raw: Vec<(u64, u64)> = Vec::new();
        for hole in holes(&entries, to) {
            self.walk_hole(p, hole, &mut named, &mut raw)?;
        }
        if raw.is_empty() {
            return Ok(raw);
        }
        let layout = self.layout_of(p.start, &entries, p.end)?;
        let mut out = Vec::new();
        for (at, len) in raw {
            let header = self.read(
                at,
                HEADER_LEN.min(usize::try_from(len).unwrap_or(HEADER_LEN)),
            )?;
            if named.explains(since(at, p.start), len, &header) {
                continue;
            }
            if let Some(layout) = layout.filter(|l| l.gap_max.get() > 0) {
                let src = ReadOnly::new(&self.src, self.len);
                match torn_and_padded(&src, at, at.saturating_add(len), &layout) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    // the only failures are a read's, and a torn end too long to read, which is none
                    Err(_) => {
                        if let Some(e) = src.failed.into_inner() {
                            return Err(ReadError::Source(e));
                        }
                    }
                }
            }
            out.push((at, len));
        }
        Ok(out)
    }

    /// Walk the bytes `hole` of `p` no entry lists as a verification walks them: what its good blocks name goes to
    /// `named`, each stretch that reads as none, where it starts in the source and its length, to `raw`.
    fn walk_hole(
        &self,
        p: &PieceInfo,
        hole: Range<u64>,
        named: &mut NamedBlocks,
        raw: &mut Vec<(u64, u64)>,
    ) -> R<(), S> {
        let abs = |off: u64| p.start.saturating_add(off).min(p.end);
        let mut at = abs(hole.start);
        let mut open = false;
        walk_piece(
            at,
            abs(hole.end),
            |from, buf| self.src.read_at(from, buf),
            |s| {
                let len = match s {
                    Walked::Block(b) => {
                        named.saw(since(at, p.start), b);
                        open = false;
                        wide(b.len())
                    }
                    Walked::Raw(r) => {
                        let len = wide(r.len());
                        match raw.last_mut() {
                            Some((_, n)) if open => *n = n.saturating_add(len),
                            _ => raw.push((at, len)),
                        }
                        open = true;
                        len
                    }
                };
                at = at.saturating_add(len);
            },
        )
        .map_err(ReadError::Source)?;
        Ok(())
    }
}

/// The stretches of a piece from its start to `to` that none of `entries` lists.
pub(super) fn holes(entries: &[crate::index::IndexEntry], to: u64) -> Vec<Range<u64>> {
    let mut listed: Vec<(u64, u64)> = entries
        .iter()
        .map(|e| (e.offset, e.offset.saturating_add(u64::from(e.len))))
        .collect();
    listed.sort_unstable();
    let mut out = Vec::new();
    let mut at = 0;
    for (from, end) in listed {
        if from >= to {
            break;
        }
        if from > at {
            out.push(at..from);
        }
        at = end.max(at);
    }
    if at < to {
        out.push(at..to);
    }
    out
}

/// A [ByteSource] as the sink the resume's rules read ([torn_and_padded]): every write is refused.
struct ReadOnly<'a, S: ByteSource> {
    src: &'a S,
    len: u64,
    /// The source's error, which [NotDone] stands for
    failed: RefCell<Option<S::Error>>,
}

impl<'a, S: ByteSource> ReadOnly<'a, S> {
    fn new(src: &'a S, len: u64) -> Self {
        Self {
            src,
            len,
            failed: RefCell::new(None),
        }
    }
}

/// A read of [ReadOnly] that failed, or a write to it.
#[derive(Debug)]
struct NotDone;

impl core::fmt::Display for NotDone {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("a source read as a sink failed, or was written to")
    }
}

impl core::error::Error for NotDone {}

impl<S: ByteSource> TapeSink for ReadOnly<'_, S> {
    type Error = NotDone;

    fn write_all(&mut self, _bytes: &[u8]) -> Result<(), NotDone> {
        Err(NotDone)
    }

    fn sync(&mut self) -> Result<(), NotDone> {
        Err(NotDone)
    }

    fn close(&mut self) -> Result<(), NotDone> {
        Err(NotDone)
    }

    fn size(&self) -> Result<u64, NotDone> {
        Ok(self.len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), NotDone> {
        self.src.read_at(offset, buf).map_err(|e| {
            self.failed.replace(Some(e));
            NotDone
        })
    }

    fn truncate(&mut self, _len: u64) -> Result<(), NotDone> {
        Err(NotDone)
    }

    fn rebase(&mut self, _base: u64) -> Result<(), NotDone> {
        Err(NotDone)
    }
}
