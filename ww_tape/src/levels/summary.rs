//! Summaries of levels chunks: how often each signal changed in a run of chunks, when, and to which levels.
//!
//! A chunk's directory is the lowest level. A block of level 0 here holds the same of [SUMMARY_CHUNKS] chunks, one of
//! the next level that of as many blocks below, so an overview reads few blocks however long the track is. It is a
//! summary block ([summary](crate::summary)) of the tree [Tree::Levels], with one node: its head names the changes
//! and ticks it covers. A reader that doesn't know the tree skips it.
//!
//! ```text
//! body
//!   u32   the bank's check, as in a directory
//!   u8    codec of the rest: RAW or LZ4
//!   uvar  step: the ticks one unit of the times below stands for, 1 and up
//!   uvar  n signals, those that changed or were not known somewhere in the run
//!   n × uvar  signal, less that before; the first as it is
//!   n × uvar  changes
//!   n × uvar  first change, in steps after the block's first tick; 0 without a change
//!   n × uvar  last change, in steps after the first
//!   n × uvar  levels seen × 2, plus 1 where the signal was not known somewhere in the run
//! ```
//!
//! **What it keeps.** A change is never lost: a pulse of one tick is two changes. A level is never lost: the levels
//! seen are those after any change. A level held from before the run is in its first chunk's frame, not here.
//!
//! Chunks are taken in runs from a piece's first one, so a piece's summaries say nothing of another piece. A lost
//! summary is made again from the chunks.

use alloc::vec;
use alloc::vec::Vec;

use ww_tape_codecs::varint::{Reader, push_uvar};

use super::directory::{Directory, gcd};
use super::frame::{FrameError, plain};
use super::write::{smaller, wide};
use super::{BANK_SIGNALS_MAX, BankShape, LevelSet};
use crate::chunk::ChunkHead;
use crate::summary::{Layout, SummaryError, SummaryHead, SummaryWriter, Tree, summary_len};
use crate::{BlockId, BoundError, Codec, ItemNum, TileCoords, TrackId, TrackNum};

/// Chunks of a summary block of level 0, and blocks below one of a level above.
pub const SUMMARY_CHUNKS: usize = 16;
/// The highest level a writer makes: a block of it covers 16^4 chunks, 18 hours of one a second.
pub const SUMMARY_LEVEL_MAX: u8 = 3;
/// Most bytes of a body unpacked: a step and a count, then five fields a signal.
const BODY_LEN_MAX: usize = 20 + BANK_SIGNALS_MAX * (3 + 10 + 10 + 10 + 3);
/// Bytes before the packed part of a body: the bank's check and the codec.
const BODY_HEAD_LEN: u32 = 5;
/// Fewest bytes of one signal's fields.
const ROW_LEN_MIN: usize = 5;

/// What one signal did in a run of chunks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SignalSummary {
    /// The signal's number in its bank.
    pub signal: u32,
    /// Its changes; 0 where it only was not known.
    pub changes: u64,
    /// The tick of the first change; the run's start without one.
    pub first: i64,
    /// The tick of the last change; the run's start without one.
    pub last: i64,
    /// The levels after any of the changes, on any wire.
    pub seen: LevelSet,
    /// Whether it was not known somewhere in the run.
    pub gap: bool,
}

impl SignalSummary {
    /// Take in `other`, of the same signal and a later run.
    fn join(&mut self, other: &Self) {
        if other.changes > 0 {
            if self.changes == 0 {
                self.first = other.first;
            }
            self.last = other.last;
        }
        self.changes = self.changes.saturating_add(other.changes);
        self.seen = self.seen.union(other.seen);
        self.gap |= other.gap;
    }
}

/// Why the body of a levels summary can't be read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LevelsSummaryError {
    /// The block's head doesn't read.
    Head(SummaryError),
    /// The block is a summary of another tree.
    Tree(Tree),
    /// The body's bytes can't be had.
    Column(FrameError),
    /// The summary is of a bank of other signals.
    Bank,
    /// The body ends early, or bytes follow it.
    Length,
    /// A count or a signal is over its bound.
    Bound(BoundError),
    /// Row `row` is not one a writer writes: out of order, its times leave the run, or it says nothing.
    Row { row: usize },
    /// The rows hold another number of changes or another last tick than the head.
    Totals,
}

impl core::fmt::Display for LevelsSummaryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Head(e) => write!(f, "{e}"),
            Self::Tree(t) => write!(f, "a summary of tree {t:?}, not of levels"),
            Self::Column(e) => write!(f, "{e}"),
            Self::Bank => write!(f, "a summary of a bank of other signals"),
            Self::Length => write!(f, "a levels summary of another length than it says"),
            Self::Bound(e) => write!(f, "{e}"),
            Self::Row { row } => write!(f, "row {row} of a levels summary is out of range"),
            Self::Totals => write!(f, "rows that don't add up to the summary's head"),
        }
    }
}

impl core::error::Error for LevelsSummaryError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Head(e) => Some(e),
            Self::Column(e) => Some(e),
            Self::Bound(e) => Some(e),
            _ => None,
        }
    }
}

/// What the signals of a bank did in a run of chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelsSummary {
    /// 0 for a run of chunks, else a run of summaries of the level below.
    pub level: u8,
    /// Changes of the track before the run.
    pub first_item: ItemNum,
    /// Changes in the run.
    pub items: u64,
    /// The tick the run starts at.
    pub start: i64,
    /// The tick of its last change; the start without one.
    pub last: i64,
    /// The tick it is known up to.
    pub end: i64,
    /// By signal: those that changed or were not known.
    signals: Vec<SignalSummary>,
}

impl LevelsSummary {
    /// The summary of one chunk with head `head`, from its directory.
    fn of_chunk(head: &ChunkHead, directory: &Directory) -> Self {
        let mut signals: Vec<SignalSummary> = Vec::new();
        for e in directory.entries() {
            let one = SignalSummary {
                signal: e.signal,
                changes: u64::from(e.changes),
                first: if e.is_gap() { head.first_tick } else { e.first },
                last: if e.is_gap() { head.first_tick } else { e.last },
                seen: e.seen,
                gap: e.is_gap(),
            };
            match signals.last_mut().filter(|s| s.signal == e.signal) {
                Some(s) => s.join(&one),
                None => signals.push(one),
            }
        }
        Self {
            level: 0,
            first_item: head.first_item,
            items: u64::from(head.count),
            start: head.first_tick,
            last: head.last_tick,
            end: head.latest_end,
            signals,
        }
    }

    /// The signals that changed or were not known in the run, by number.
    pub fn signals(&self) -> &[SignalSummary] {
        &self.signals
    }

    /// What signal `signal` did in the run; None where it held its level.
    pub fn signal(&self, signal: u32) -> Option<&SignalSummary> {
        let at = self.signals.binary_search_by_key(&signal, |s| s.signal);
        self.signals.get(at.ok()?)
    }

    /// Take in `next`, the run after this one.
    fn join(&mut self, next: &Self) {
        let mut out = Vec::with_capacity(self.signals.len().max(next.signals.len()));
        let mut mine = self.signals.iter().peekable();
        let mut theirs = next.signals.iter().peekable();
        loop {
            let one = match (mine.peek(), theirs.peek()) {
                (Some(a), Some(b)) if a.signal == b.signal => {
                    let mut one = **a;
                    one.join(b);
                    mine.next();
                    theirs.next();
                    one
                }
                (Some(a), b) if b.is_none_or(|b| a.signal < b.signal) => {
                    let one = **a;
                    mine.next();
                    one
                }
                (_, Some(b)) => {
                    let mut one = **b;
                    if one.changes == 0 {
                        (one.first, one.last) = (self.start, self.start);
                    }
                    theirs.next();
                    one
                }
                _ => break,
            };
            out.push(one);
        }
        self.signals = out;
        self.items = self.items.saturating_add(next.items);
        if next.items > 0 {
            self.last = self.last.max(next.last);
        }
        self.end = self.end.max(next.end);
    }

    /// The summary block's bytes, numbered `id`, of track `track`, whose bank has the check `check`
    /// ([BankShape::check]).
    pub fn block(
        &self,
        id: BlockId,
        track_id: TrackId,
        track: TrackNum,
        check: u32,
    ) -> Result<Vec<u8>, SummaryError> {
        let (codec, body) = smaller(self.body());
        let too_long = SummaryError::TooLong { len: body.len() };
        let body_len = u32::try_from(body.len()).map_err(|_over| too_long)?;
        let head = SummaryHead {
            track_id,
            track_number: track,
            tree: Tree::Levels,
            level: self.level,
            node_shift: 0,
            layout: Layout::Levels {
                body_len: body_len.checked_add(BODY_HEAD_LEN).ok_or(too_long)?,
            },
            first_item: self.first_item,
            items: self.items,
            first_tick: self.start,
            last_tick: self.last,
            latest_end: self.end,
            tile: TileCoords::NONE,
        };
        let mut buf = vec![0; summary_len(&head)?];
        let mut w = SummaryWriter::new(&mut buf, id, &head)?;
        let to = w.body_mut().iter_mut();
        let from = check.to_le_bytes().into_iter().chain([codec.0]).chain(body);
        to.zip(from).for_each(|(to, from)| *to = from);
        w.finish();
        Ok(buf)
    }

    /// The body past its codec, unpacked.
    fn body(&self) -> Vec<u8> {
        let times = || {
            self.signals.iter().map(|s| {
                (
                    s.first.wrapping_sub(self.start).cast_unsigned(),
                    s.last.wrapping_sub(s.first).cast_unsigned(),
                )
            })
        };
        let step = times()
            .fold(0, |s, (first, last)| gcd(gcd(s, first), last))
            .max(1);
        let mut out = Vec::new();
        push_uvar(&mut out, step);
        push_uvar(&mut out, wide(self.signals.len()));
        let mut before = 0;
        for s in &self.signals {
            push_uvar(&mut out, u64::from(s.signal.saturating_sub(before)));
            before = s.signal;
        }
        for s in &self.signals {
            push_uvar(&mut out, s.changes);
        }
        times().for_each(|(first, _)| push_uvar(&mut out, first.checked_div(step).unwrap_or(0)));
        times().for_each(|(_, last)| push_uvar(&mut out, last.checked_div(step).unwrap_or(0)));
        for s in &self.signals {
            push_uvar(&mut out, (u64::from(s.seen.bits()) << 1) | u64::from(s.gap));
        }
        out
    }

    /// Read the summary block `block` of a bank of `shape`, its CRC checked by the caller
    /// ([Block::read](crate::Block::read)).
    pub fn read(block: &[u8], shape: &BankShape) -> Result<Self, LevelsSummaryError> {
        let (head, body, _) = SummaryHead::read(block).map_err(LevelsSummaryError::Head)?;
        if head.tree != Tree::Levels {
            return Err(LevelsSummaryError::Tree(head.tree));
        }
        let (check, body) = body.split_first_chunk().ok_or(LevelsSummaryError::Length)?;
        if u32::from_le_bytes(*check) != shape.check() {
            return Err(LevelsSummaryError::Bank);
        }
        let (codec, column) = body.split_first().ok_or(LevelsSummaryError::Length)?;
        let mut buf = Vec::new();
        let bytes = plain(Codec(*codec), column, BODY_LEN_MAX, &mut buf)
            .map_err(LevelsSummaryError::Column)?;
        let signals = read_rows(bytes, &head, shape)?;
        Ok(Self {
            level: head.level,
            first_item: head.first_item,
            items: head.items,
            start: head.first_tick,
            last: head.last_tick,
            end: head.latest_end,
            signals,
        })
    }
}

fn read_rows(
    bytes: &[u8],
    head: &SummaryHead,
    shape: &BankShape,
) -> Result<Vec<SignalSummary>, LevelsSummaryError> {
    let short = LevelsSummaryError::Length;
    let mut r = Reader(bytes);
    let step = r.uvar().filter(|s| *s != 0).ok_or(short)?;
    let n = r
        .uvar_file()
        .ok_or(short)?
        .at_most(shape.signals().len().min(bytes.len() / ROW_LEN_MIN))
        .map_err(LevelsSummaryError::Bound)?;
    let mut rows: Vec<SignalSummary> = Vec::with_capacity(n);
    let mut signal = 0usize;
    for row in 0..n {
        let left = shape.signals().len().saturating_sub(signal);
        let more = r.uvar_file().ok_or(short)?;
        let more = more.below(left).map_err(LevelsSummaryError::Bound)?;
        if more == 0 && row > 0 {
            return Err(LevelsSummaryError::Row { row });
        }
        // below the bank's signals, at most BANK_SIGNALS_MAX
        signal = signal.saturating_add(more);
        rows.push(SignalSummary {
            signal: u32::try_from(signal).unwrap_or(u32::MAX),
            changes: 0,
            first: head.first_tick,
            last: head.first_tick,
            seen: LevelSet::EMPTY,
            gap: false,
        });
    }
    let mut total = 0u64;
    for s in &mut rows {
        s.changes = r.uvar().ok_or(short)?;
        total = total
            .checked_add(s.changes)
            .ok_or(LevelsSummaryError::Totals)?;
    }
    let later = |from: i64, steps: u64| {
        steps
            .checked_mul(step)
            .and_then(|t| from.checked_add_unsigned(t))
            .filter(|t| *t <= head.last_tick)
    };
    for (row, s) in rows.iter_mut().enumerate() {
        let steps = r.uvar().ok_or(short)?;
        s.first = later(s.first, steps).ok_or(LevelsSummaryError::Row { row })?;
    }
    let mut last = head.first_tick;
    for (row, s) in rows.iter_mut().enumerate() {
        let steps = r.uvar().ok_or(short)?;
        s.last = later(s.first, steps).ok_or(LevelsSummaryError::Row { row })?;
        last = last.max(s.last);
    }
    for (row, s) in rows.iter_mut().enumerate() {
        let bits = r.uvar().ok_or(short)?;
        s.gap = bits & 1 == 1;
        s.seen = u16::try_from(bits >> 1)
            .ok()
            .and_then(LevelSet::from_bits)
            .filter(|set| {
                let of = shape.signal(s.signal);
                let held = of.is_some_and(|of| set.is_within(of.alphabet.levels()));
                let idle = s.changes == 0;
                held && (*set == LevelSet::EMPTY) == idle
                    && (!idle || (s.gap && s.last == head.first_tick))
            })
            .ok_or(LevelsSummaryError::Row { row })?;
    }
    if !r.0.is_empty() {
        return Err(short);
    }
    if total != head.items || last != head.last_tick {
        return Err(LevelsSummaryError::Totals);
    }
    Ok(rows)
}

/// The open summaries of a levels track in one piece: fed each chunk, it gives the summaries that are full.
#[derive(Clone, Debug, Default)]
pub struct LevelsSummaries {
    /// By level: what is joined so far and of how many parts
    open: Vec<(LevelsSummary, usize)>,
}

impl LevelsSummaries {
    /// Take in the track's next chunk, of head `head`; the summaries it fills, lowest level first.
    pub fn add(&mut self, head: &ChunkHead, directory: &Directory) -> Vec<LevelsSummary> {
        let mut out = Vec::new();
        self.join(LevelsSummary::of_chunk(head, directory), &mut out);
        out
    }

    /// Take in a summary read back, of the chunks after those taken so far, as the block of its level it is.
    ///
    /// So a writer that goes on with a piece reads its newest summaries and the chunks after them, not every chunk.
    ///
    /// It gives the summaries above that this fills: a crash came before they were written.
    pub fn add_summary(&mut self, summary: LevelsSummary) -> Vec<LevelsSummary> {
        let mut out = Vec::new();
        let mut up = summary;
        up.level = up.level.saturating_add(1);
        self.join(up, &mut out);
        out
    }

    /// Join `part` into the open summary of its level, and that into the one above once it is full.
    fn join(&mut self, part: LevelsSummary, out: &mut Vec<LevelsSummary>) {
        let mut part = part;
        while part.level <= SUMMARY_LEVEL_MAX {
            let level = part.level;
            let of_level = |(s, _): &(LevelsSummary, usize)| s.level == level;
            let Some(at) = self.open.iter().position(of_level) else {
                self.open.push((part, 1));
                return;
            };
            let Some((open, parts)) = self.open.get_mut(at) else {
                return;
            };
            open.join(&part);
            *parts = parts.saturating_add(1);
            if *parts < SUMMARY_CHUNKS {
                return;
            }
            let (full, _) = self.open.swap_remove(at);
            part = full.clone();
            part.level = part.level.saturating_add(1);
            out.push(full);
        }
    }

    /// The summaries still open, lowest level first, for the end of a piece: every chunk is then in one of level 0.
    /// None of a level above with a single part, which that part itself says as well.
    ///
    /// An open summary holds the parts of its level that are full. The rest of a level lies in the open one below.
    pub fn finish(&mut self) -> Vec<LevelsSummary> {
        let mut open = core::mem::take(&mut self.open);
        open.retain(|(s, parts)| s.level == 0 || *parts > 1);
        open.sort_by_key(|(s, _)| s.level);
        open.into_iter().map(|(s, _)| s).collect()
    }
}
