//! An older end of a piece written on after its close, lost in the middle: its close and tail, the append head behind
//! them, and what the same bytes held beside. The blocks behind the hole are the piece's where that is proven, and the
//! resume goes on after them, the hole left as it is and named ([LostEnd]).
//!
//! The last close and its tail, whole behind the hole, prove it: every block before them was the piece's. Where the
//! last end is torn, a block right behind the hole that states its own place does: an append head whose tail ends where
//! it stands, or an index block that points back at the end before the hole. Both state offsets from the piece's
//! start, so neither one of a tape carried in an item does, nor one of an older copy of this tape. Each hole needs a
//! proof of its own; without one the resume refuses, and says which is missing ([MissingProof]).

use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::{
    Found, JUNK_READ_MAX, Layout, RESUME_LOOK_MAX, RESUME_PROBES_MAX, ResumeWalk, Step, Walk, What,
    WholeClose, WriteError, block_of, close_in, good_block_after, is_final, pad, sink_err, wide,
    window_of,
};
use crate::index::{BlockCount, IndexBlock, IndexEntry, is_structural};
use crate::piece::named::{EndMarks, NamedBlocks};
use crate::piece::{APPEND_HEAD_LEN, AppendHead, CloseBlock, TAIL_LEN, Tail};
use crate::sink::TapeSink;
use crate::writer::{ResumeError, TapeWriter};
use crate::{Block, BlockKind, CRC_LEN, FromFile, HEADER_LEN, MAGIC, MAX_BLOCK_LEN, block_len};

/// A stretch of the piece that held an older end of it and doesn't read, which a resume went on past.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LostEnd {
    /// The bytes no block explains, from the piece's start; they stay in the file.
    pub bytes: Range<u64>,
    /// The counted blocks lost in them: chunks, summaries and records of data. With 0 they held the end alone, or puts
    /// beside it. None when the blocks around them don't tell.
    pub blocks: Option<u64>,
}

/// Why a resume doesn't take the good block of [ResumeError::GoodBlockAfterCut] for one the piece goes on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MissingProof {
    /// No damage lies between the end and the block: a piece goes on after its end with an append head alone.
    NoDamage,
    /// Neither an append head nor an index block behind the damage states its own place in the piece.
    NoPlace,
    /// The first index block behind the damage points back at none of the blocks that end the piece before it.
    IndexChain,
    /// The first append head behind the damage names an end elsewhere, or a good block lies between the damage and the
    /// end it names: more than an end was lost.
    AppendHead,
    /// The one block that proves it is the final index of the last end, torn, which a resume cuts off.
    TornEnd,
}

impl core::fmt::Display for MissingProof {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::NoDamage => "no damage lies before it, and no append head goes on there",
            Self::NoPlace => {
                "no append head or index block behind the damage states its place in the piece"
            }
            Self::IndexChain => {
                "the index block behind the damage doesn't point back at an end before it"
            }
            Self::TornEnd => "the block that proves its place lies in the torn end to be cut off",
            Self::AppendHead => "the append head behind the damage names no end lost in it alone",
        })
    }
}

/// The refusal of a resume for the good block at `offset`.
pub(super) fn refused<E>(offset: u64, missing: MissingProof) -> WriteError<E> {
    WriteError::Resume(ResumeError::GoodBlockAfterCut { offset, missing })
}

/// A hole the walk goes on past.
#[derive(Clone, Debug)]
pub(super) struct EndHole {
    /// From the end begun before it to the first block of the piece behind it
    pub(super) range: Range<u64>,
    /// The good blocks in the range that are the piece's; any other is one of a tape carried in an item
    pub(super) own: Vec<u64>,
    /// An index that reads lists every block of the range: what it doesn't list held no record
    pub(super) listed: bool,
}

impl EndHole {
    /// Whether a good block at `at` in the hole isn't the piece's.
    pub(super) fn hides(&self, at: u64) -> bool {
        self.range.contains(&at) && !self.own.contains(&at)
    }
}

/// A hole proven: from its first byte to the block that proves it.
#[derive(Clone, Debug)]
pub(super) struct Proven {
    range: Range<u64>,
    listed: bool,
}

/// What a proof behind a hole gives.
struct Proof {
    /// The first good block of the piece behind the hole
    from: u64,
    /// The block that proves it
    at: u64,
    /// The entries it lists, when it is an index block
    entries: Option<Vec<IndexEntry>>,
}

/// Whether step `s` is a good block.
pub(super) fn is_good<S: TapeSink>(src: &S, s: &Step) -> Result<bool, WriteError<S::Error>> {
    Ok(block_of(src, s)?.is_some_and(|b| Block::read(&b).is_ok()))
}

/// The good block at `at` in `src`, when it ends by `end`.
fn good_at<S: TapeSink>(
    src: &S,
    at: u64,
    end: u64,
) -> Result<Option<Vec<u8>>, WriteError<S::Error>> {
    if end.saturating_sub(at) < wide(HEADER_LEN) {
        return Ok(None);
    }
    let mut header = [0u8; HEADER_LEN];
    src.read_at(at, &mut header)
        .map_err(sink_err("reading back a block header"))?;
    let Some(len) = block_len(&header)
        .ok()
        .filter(|len| at.checked_add(wide(*len)).is_some_and(|to| to <= end))
    else {
        return Ok(None);
    };
    let mut block = vec![0u8; len];
    src.read_at(at, &mut block)
        .map_err(sink_err("reading back a block behind damage"))?;
    Ok(Block::read(&block).is_ok().then_some(block))
}

/// Where a block lies and its bytes.
type Placed = (u64, Vec<u8>);

/// The first good append head or index block of `sessions` in `range` of `src` that states its own place, the piece
/// `size` bytes long. Reads the range once, and at most [RESUME_PROBES_MAX] blocks that claim their place whole.
fn first_placed<S: TapeSink>(
    src: &S,
    range: Range<u64>,
    size: u64,
    sessions: &BTreeSet<u32>,
) -> Result<Option<Placed>, WriteError<S::Error>> {
    let mut window = window_of(size.saturating_sub(range.start));
    let mut probes = 0usize;
    let mut at = range.start;
    while at < range.end && size.saturating_sub(at) >= wide(HEADER_LEN) {
        let n =
            usize::try_from(size.saturating_sub(at)).map_or(JUNK_READ_MAX, |n| n.min(window.len()));
        let w = window.get_mut(..n).unwrap_or_default();
        src.read_at(at, w)
            .map_err(sink_err("looking behind damage"))?;
        for (i, header) in w.windows(HEADER_LEN).enumerate() {
            if !header.starts_with(&MAGIC) {
                continue;
            }
            let place = at.saturating_add(wide(i));
            if place >= range.end {
                return Ok(None);
            }
            let kind = header.get(5).copied().map(BlockKind::from_u8);
            let is_own =
                crate::bytes::le_u32(header, 24).is_some_and(|session| sessions.contains(&session));
            if !is_own || !matches!(kind, Some(BlockKind::AppendHead | BlockKind::Index)) {
                continue;
            }
            if !claims_place(src, kind, place, size)? {
                continue;
            }
            if probes >= RESUME_PROBES_MAX {
                return Ok(None);
            }
            probes = probes.saturating_add(1);
            if let Some(block) = good_at(src, place, size)? {
                return Ok(Some((place, block)));
            }
        }
        // the next window starts at the first header this one doesn't hold whole
        at = at.saturating_add(wide(n.saturating_sub(HEADER_LEN - 1)));
    }
    Ok(None)
}

/// Whether the block of `kind` at `at` in `src` says that it lies there, by its fixed part alone.
fn claims_place<S: TapeSink>(
    src: &S,
    kind: Option<BlockKind>,
    at: u64,
    size: u64,
) -> Result<bool, WriteError<S::Error>> {
    let mut head = [0u8; APPEND_HEAD_LEN];
    if size.saturating_sub(at) < wide(APPEND_HEAD_LEN) {
        return Ok(false);
    }
    src.read_at(at, &mut head)
        .map_err(sink_err("reading back a block behind damage"))?;
    Ok(match kind {
        Some(BlockKind::AppendHead) => Block::read(&head)
            .ok()
            .and_then(|b| AppendHead::read(&b).ok())
            .is_some_and(|h| {
                h.close_offset < h.tail_offset
                    && h.tail_offset.checked_add(wide(TAIL_LEN)) == Some(at)
            }),
        _ => IndexBlock::stated_offset(&head) == Some(at),
    })
}

impl Layout {
    /// Whether the piece is proven to go on behind the damage at `at`, and then whether an index lists all of it.
    pub(super) fn proves(&self, at: u64) -> Option<bool> {
        if self.whole_end.is_some_and(|close| at < close) {
            return Some(self.listed);
        }
        self.proven
            .iter()
            .find(|p| (p.range.start..=p.range.end).contains(&at))
            .map(|p| p.listed)
    }

    /// Whether the last close is whole and an index lists the block at `at` before it.
    fn lists_before_end(&self, at: u64) -> bool {
        self.whole_end.is_some_and(|close| at < close) && self.entries.contains_key(&at)
    }

    /// Where the first hole starts whose proof lies past `kept`, in the bytes a resume cuts off.
    pub(super) fn proven_in_cut(&self, kept: u64) -> Option<u64> {
        let cut = self.proven.iter().find(|p| p.range.end >= kept);
        cut.map(|p| p.range.start)
    }

    /// Whether a proven hole starts at `at`.
    pub(super) fn hole_at(&self, at: u64) -> Option<bool> {
        let hole = self.proven.iter().find(|p| p.range.start == at);
        hole.map(|p| p.listed)
    }

    /// `step`, ended before the first block that states its own place when it holds one: no index lists an append head
    /// or an index block, so bytes no block explains hide them. Of a piece whose last close is whole alone.
    pub(super) fn to_placed<S: TapeSink>(
        &self,
        src: &S,
        step: Step,
        sessions: &BTreeSet<u32>,
    ) -> Result<Step, WriteError<S::Error>> {
        if self.whole_end.is_none() || !matches!(step.what, What::Junk) {
            return Ok(step);
        }
        let placed = first_placed(src, step.at..step.end(), self.end, sessions)?;
        Ok(match placed {
            Some((at, _)) if at > step.at => Step::junk(step.at, at),
            _ => step,
        })
    }

    /// Prove that the piece goes on behind the damage that starts at `hole`, met at `at` (a later place in it, or the
    /// same), and take what lies behind into the layout. `anchors` are the blocks that end the piece before it.
    pub(super) fn prove<S: TapeSink>(
        &mut self,
        src: &S,
        (hole, at): (u64, u64),
        size: u64,
        anchors: &[u64],
        sessions: &BTreeSet<u32>,
    ) -> Result<Result<(), MissingProof>, WriteError<S::Error>> {
        let proof = match Self::proof(src, hole, size, anchors, sessions)? {
            Ok(proof) => proof,
            Err(missing) => return Ok(Err(missing)),
        };
        if proof.from > at {
            self.gaps.insert(at, proof.from.saturating_sub(at));
        }
        let listed = proof.entries.is_some();
        for e in proof.entries.into_iter().flatten() {
            let known = self.entries.entry(e.offset).or_default();
            if !known.contains(&e) {
                known.push(e);
            }
        }
        self.proven.push(Proven {
            range: hole..proof.at,
            listed,
        });
        self.end = self.end.max(self.good_to(src, proof.at, size)?);
        Ok(Ok(()))
    }

    /// The proof behind the damage at `hole`, looked for [RESUME_LOOK_MAX] bytes far: the first block there that states
    /// its own place.
    fn proof<S: TapeSink>(
        src: &S,
        hole: u64,
        size: u64,
        anchors: &[u64],
        sessions: &BTreeSet<u32>,
    ) -> Result<Result<Proof, MissingProof>, WriteError<S::Error>> {
        let look = hole..size.min(hole.saturating_add(RESUME_LOOK_MAX));
        let Some((at, bytes)) = first_placed(src, look, size, sessions)? else {
            return Ok(Err(MissingProof::NoPlace));
        };
        let block = Block::read(&bytes).map_err(WriteError::Block)?;
        if let Ok(head) = AppendHead::read(&block) {
            return Self::by_head(src, (hole, at), &head, anchors, sessions);
        }
        let Ok(index) = IndexBlock::read(&block) else {
            return Ok(Err(MissingProof::NoPlace));
        };
        if !index.prev().is_some_and(|prev| anchors.contains(&prev)) {
            return Ok(Err(MissingProof::IndexChain));
        }
        let mut entries: Vec<IndexEntry> = index
            .entries()
            .filter(|e| (hole..at).contains(&e.offset))
            .collect();
        entries.sort_by_key(|e| e.offset);
        Ok(match Self::listed_to(src, &entries, at)? {
            Some(from) => Ok(Proof {
                from,
                at,
                entries: Some(entries),
            }),
            None => Err(MissingProof::IndexChain),
        })
    }

    /// Where the first good block of `entries` starts, which an index block at `to` lists in file order; `to` without
    /// one. None when the blocks from there on, listed or good, don't lead to `to`.
    fn listed_to<S: TapeSink>(
        src: &S,
        entries: &[IndexEntry],
        to: u64,
    ) -> Result<Option<u64>, WriteError<S::Error>> {
        let mut first = None;
        let mut at = 0u64;
        for e in entries {
            // a block of several state records has an entry for each
            if first.is_some() || e.offset < at {
                continue;
            }
            at = e.offset.saturating_add(u64::from(e.len));
            if good_at(src, e.offset, to)?.is_some_and(|b| wide(b.len()) == u64::from(e.len)) {
                first = Some(e.offset);
            }
        }
        let Some(from) = first else {
            return Ok(Some(to));
        };
        let mut at = from;
        while at < to {
            let listed = entries
                .get(entries.partition_point(|e| e.offset < at))
                .filter(|e| e.offset == at)
                .map(|e| u64::from(e.len).max(1));
            let len = match listed {
                Some(len) => len,
                None => match good_at(src, at, to)? {
                    Some(b) => wide(b.len()),
                    None => return Ok(None),
                },
            };
            at = at.saturating_add(len);
        }
        Ok((at == to).then_some(from))
    }

    /// The proof that the append head `head` at `at` gives of the damage at `hole`: it names an end that lies there.
    fn by_head<S: TapeSink>(
        src: &S,
        (hole, at): (u64, u64),
        head: &AppendHead,
        anchors: &[u64],
        sessions: &BTreeSet<u32>,
    ) -> Result<Result<Proof, MissingProof>, WriteError<S::Error>> {
        let by = |from| {
            Ok(Ok(Proof {
                from,
                at,
                entries: None,
            }))
        };
        if head.close_offset < hole {
            // the close reads, its tail doesn't
            return if anchors.contains(&head.close_offset) {
                by(at)
            } else {
                Ok(Err(MissingProof::AppendHead))
            };
        }
        // a good block before the end named is one a resume must not pass over
        if good_block_after(src, hole, head.close_offset, sessions)?.is_some() {
            return Ok(Err(MissingProof::AppendHead));
        }
        let close = good_at(src, head.close_offset, head.tail_offset)?.is_some_and(|b| {
            let close = Block::read(&b).ok().and_then(|b| {
                let hash = CloseBlock::read(&b).ok()?.close().hash;
                Some((hash, wide(b.bytes().len())))
            });
            close
                == Some((
                    head.hash,
                    head.tail_offset.saturating_sub(head.close_offset),
                ))
        });
        if close {
            return by(head.close_offset);
        }
        let tail = good_at(src, head.tail_offset, at)?
            .and_then(|b| Tail::read(&b).ok())
            .is_some_and(|t| t.piece_len == at && t.hash == head.hash);
        by(if tail { head.tail_offset } else { at })
    }

    /// Where the good blocks from the one at `from` on end, a torn end a resume wrote on past taken for one.
    fn good_to<S: TapeSink>(
        &self,
        src: &S,
        from: u64,
        size: u64,
    ) -> Result<u64, WriteError<S::Error>> {
        let mut at = from;
        loop {
            if let Some(b) = good_at(src, at, size)? {
                at = at.saturating_add(wide(b.len()));
                continue;
            }
            let end = at.saturating_add(self.gap_max).saturating_add(1).min(size);
            let went_on = if self.align == 0 {
                None
            } else {
                pad::went_on_in(src, at, end, size, self.align)?
            };
            match went_on {
                Some(to) if good_at(src, to, size)?.is_some() => at = to,
                _ => return Ok(at),
            }
        }
    }
}

/// The blocks that end the piece before a hole, which an index block behind it may point back at: the good final index
/// blocks and close records among the steps `ending`, or those of the close `whole` the walk starts after.
pub(super) fn anchors<S: TapeSink>(
    src: &S,
    ending: &[Step],
    whole: Option<&WholeClose>,
) -> Result<Vec<u64>, WriteError<S::Error>> {
    let mut out = Vec::new();
    if let Some(((at, close), _)) = whole {
        out.push(*at);
        out.extend(close.final_index);
    }
    for s in ending {
        let Some(bytes) = block_of(src, s)? else {
            continue;
        };
        let is_close = Block::read(&bytes).is_ok_and(|b| CloseBlock::read(&b).is_ok());
        if is_close || is_final(&bytes, s.at) {
            out.push(s.at);
        }
    }
    Ok(out)
}

/// What the good block of `src` from `at` to `end` says of its producer's count.
pub(super) fn count_at<S: TapeSink>(
    src: &S,
    at: u64,
    end: u64,
) -> Result<Option<BlockCount>, WriteError<S::Error>> {
    let block = good_at(src, at, end)?;
    Ok(block.and_then(|b| Block::read(&b).ok().map(|b| BlockCount::of(&b))))
}

/// Whether the walk goes on past damage after an end of the piece.
pub(super) enum GoesOn {
    Yes,
    /// The layout holds the proof now: the step is taken again
    Again,
    No,
}

impl ResumeWalk {
    /// Go on past the damage at `step`, met where the blocks [Self::ending] or the close `whole` end the piece, when it
    /// is proven that the piece goes on behind it; a proof looked for here goes into `layout`, and the caller takes the
    /// step again then.
    pub(super) fn goes_on_past<S: TapeSink>(
        &mut self,
        sink: &S,
        layout: &mut Layout,
        step: &Step,
        size: u64,
        whole: Option<&WholeClose>,
    ) -> Result<GoesOn, WriteError<S::Error>> {
        let mut own = Vec::new();
        let mut hurt = None;
        for e in &self.ending {
            if is_good(sink, e)? {
                own.push(e.at);
            } else {
                hurt.get_or_insert(e.at);
            }
        }
        if hurt.is_none() && !is_good(sink, step)? {
            hurt = Some(step.at);
        }
        let Some(hole) = hurt else {
            // the final index of a torn end that a resume wrote on behind: the last close, whole, lists the next block
            if whole.is_none() && layout.lists_before_end(step.at) {
                return Ok(GoesOn::Yes);
            }
            self.missing = Some(MissingProof::NoDamage);
            return Ok(GoesOn::No);
        };
        if let Some(listed) = layout.proves(step.at) {
            let from = self.ending.first().map_or(step.at, |e| e.at);
            self.open = Some(EndHole {
                range: from..step.at,
                own,
                listed,
            });
            return Ok(GoesOn::Yes);
        }
        let anchors = anchors(sink, &self.ending, whole)?;
        let to = (hole, step.at);
        Ok(
            match layout.prove(sink, to, size, &anchors, &self.sessions)? {
                Ok(()) => GoesOn::Again,
                Err(missing) => {
                    self.missing = Some(missing);
                    GoesOn::No
                }
            },
        )
    }

    /// Take the steps that end the piece before a hole gone on past as kept: a close among them that reads was whole,
    /// as the piece went on behind it.
    pub(super) fn keep_ending<S: TapeSink>(
        &mut self,
        sink: &S,
    ) -> Result<(), WriteError<S::Error>> {
        if let Some((at, close)) = close_in(sink, &self.ending)?
            && let Some(step) = self.ending.iter().find(|s| s.at == at)
        {
            self.closes.insert(at, (step.end(), close));
        }
        self.ending.drain(..).for_each(|e| self.kept.take(&e));
        Ok(())
    }

    /// Note `step` where a hole that held an older end starts or ends.
    pub(super) fn note_hole<S: TapeSink>(
        &mut self,
        sink: &S,
        layout: &Layout,
        step: &Step,
    ) -> Result<(), WriteError<S::Error>> {
        if self.open.is_none() && self.ending.is_empty() {
            let is_head = matches!(
                step.what,
                What::Block {
                    kind: BlockKind::AppendHead,
                    ..
                }
            );
            let started = match self.junk {
                // an append head right behind the damage: the tail before it lies there
                Some(from) if is_head => Some((from, layout.proves(from).unwrap_or(false))),
                _ => layout.hole_at(step.at).map(|listed| (step.at, listed)),
            };
            self.open = started.map(|(from, listed)| EndHole {
                range: from..step.at,
                own: Vec::new(),
                listed,
            });
        }
        if self.open.is_some() && is_good(sink, step)? {
            self.end_hole(step.at);
        }
        Ok(())
    }

    /// The hole the walk is in, if any, ends at `at`.
    fn end_hole(&mut self, at: u64) {
        if let Some(mut hole) = self.open.take() {
            hole.range.end = at;
            self.holes.push(hole);
        }
    }

    /// Walk to the end of `layout`, then on past each hole behind it that held an older end of the piece where the
    /// blocks behind prove it .
    pub(super) fn walk_past<S: TapeSink>(
        &mut self,
        sink: &S,
        layout: &mut Layout,
        mut at: u64,
        size: u64,
        mut whole_base: Option<WholeClose>,
    ) -> Result<Option<WholeClose>, WriteError<S::Error>> {
        loop {
            whole_base = self.walk(sink, layout, at, size, whole_base)?;
            let end = layout.end;
            if self.stopped || end >= size {
                break;
            }
            match good_block_after(sink, end, size, &self.sessions)? {
                None => break,
                Some(at) if at == end => {
                    self.missing = Some(MissingProof::NoDamage);
                    break;
                }
                Some(_) => {}
            }
            let anchors = anchors(sink, &self.ending, whole_base.as_ref())?;
            match layout.prove(sink, (end, end), size, &anchors, &self.sessions)? {
                Ok(()) => at = end,
                Err(missing) => {
                    self.missing = Some(missing);
                    break;
                }
            }
        }
        self.end_hole(layout.end);
        Ok(whole_base)
    }
}

/// Bytes no block explains, between the good blocks around them.
pub(super) struct BadRun {
    pub(super) at: u64,
    pub(super) end: u64,
    /// The good block right behind
    pub(super) behind: Option<Walk>,
    /// What the last good block before says of the count
    pub(super) counted: Option<BlockCount>,
}

impl<S: TapeSink> TapeWriter<S> {
    /// Replay the bytes `run` of the piece kept up to `kept_bytes`. The older end of the piece lost in them, if any, and
    /// whether an index that reads lists every block of theirs.
    pub(super) fn replay_run(
        &mut self,
        found: &Found<'_>,
        (names, marks): (&NamedBlocks, &EndMarks),
        run: &BadRun,
        (kept_bytes, layout): (u64, &crate::Layout),
        buf: &mut Vec<u8>,
    ) -> Result<Option<(LostEnd, bool)>, WriteError<S::Error>> {
        // the damaged blocks the index lists in these bytes stand by their entries, each ending before the next
        // good block and within the bytes kept; other bytes are junk
        let next_good = run.behind.map_or(kept_bytes, |n| n.at);
        let mut done = run.at;
        let mut damaged = 0u64;
        for (&x, entries) in found.entries.range(run.at..run.end) {
            let Some(e) = entries.first().filter(|_| x >= done) else {
                continue;
            };
            let Some(len) = FromFile::new(e.len)
                .at_most(MAX_BLOCK_LEN)
                .ok()
                .filter(|len| *len >= HEADER_LEN + CRC_LEN)
            else {
                continue;
            };
            let end = x.saturating_add(wide(len));
            if end > next_good.min(kept_bytes) {
                continue;
            }
            self.replay_junk(&Step::junk(done, x), true, buf)?;
            buf.resize(len, 0);
            self.sink
                .read_at(x, buf)
                .map_err(sink_err("reading back a damaged block"))?;
            self.replay_damaged(entries, *e, e.kind, buf)?;
            damaged = damaged.saturating_add(u64::from(!is_structural(e.kind) && !e.repeat));
            done = end;
        }
        // what the good block behind says of the blocks lost, and whether they may be any
        let hole = found.holes.iter().find(|h| h.range.contains(&run.at));
        let after = run
            .behind
            .map(|n| count_at(&self.sink, n.at, n.end()))
            .transpose()?
            .flatten();
        let missing = run.counted.zip(after).and_then(|(a, b)| a.missing_to(&b));
        let mut accounted = done >= run.end;
        if done < run.end {
            // what a crash left of an append, and the pad behind it, was never part of the piece
            let torn = pad::torn_and_padded(&self.sink, done, run.end, layout)?;
            // nor does a damaged index block hold a record
            let len = run.end.saturating_sub(done);
            let mut header = [0u8; HEADER_LEN];
            let n = usize::try_from(len).map_or(HEADER_LEN, |n| n.min(HEADER_LEN));
            let header = header.get_mut(..n).unwrap_or_default();
            self.sink
                .read_at(done, header)
                .map_err(sink_err("reading back a damaged header"))?;
            let damage = !torn && !names.explains(done, len, header);
            let step = Step::junk(done, run.end);
            // a close lost before its tail
            let ends_closed = run.behind.is_some_and(|n| {
                (n.len == wide(TAIL_LEN) || hole.is_some()) && names.names_to(n.at)
            });
            let no_record = hole.is_some_and(|h| h.listed)
                || ends_closed
                    && names
                        .explains_all(done..run.end, |at, buf| self.sink.read_at(at, buf))
                        .map_err(sink_err("reading back a damaged header"))?;
            accounted = no_record || !damage && hole.is_none();
            if no_record {
                // the next close still names the bytes to readers
                self.unlisted_doubted();
                self.group_damaged();
                self.pass_over(&step, buf)?;
            } else {
                self.replay_junk(&step, damage, buf)?;
            }
        }
        let unlisted = missing.map(|n| n.saturating_sub(damaged));
        let was_end = hole.is_some() || marks.held_end(&(run.at..run.end));
        if !accounted && was_end && unlisted != Some(0) {
            self.items_lost();
        }
        let is_close = found
            .lost
            .is_some_and(|l| (l.from..l.tail_at).contains(&run.at));
        if !was_end || is_close {
            return Ok(None);
        }
        // the numbers of the blocks lost are not given again
        if let Some(next) = after.and_then(|a| a.next_seq(self.session))
            && next > self.next_seq
        {
            self.next_seq = next;
        }
        let lost = LostEnd {
            bytes: run.at..run.end,
            // no block of data lay in bytes explained but those the index lists
            blocks: if accounted {
                missing.or(Some(damaged))
            } else {
                missing
            },
        };
        Ok(Some((lost, hole.is_some_and(|h| h.listed))))
    }
}
