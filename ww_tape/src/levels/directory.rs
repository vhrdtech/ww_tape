//! The directory of a levels chunk: its stretches, by signal and time ([super]).

use alloc::vec::Vec;
use core::ops::Range;

use ww_tape_codecs::varint::{Reader, push_uvar};

use super::frame::{FrameError, plain};
use super::write::wide;
use super::{
    BankShape, LEVELS_COST_MAX, LEVELS_STRETCHES_MAX, LevelSet, STRETCH_CHANGES_MAX, cost,
};
use crate::{BoundError, Codec, FromFile};

/// Most bytes of a directory: the bank's check, a step and a count, then six fields a stretch.
const DIRECTORY_LEN_MAX: usize = 24 + LEVELS_STRETCHES_MAX * ENTRY_LEN_MAX;
/// Most bytes of one stretch's fields: signal, changes, first, last, levels, place.
pub(super) const ENTRY_LEN_MAX: usize = 3 + 2 + 10 + 10 + 3 + 5;
/// Fewest bytes of one stretch's fields.
const ENTRY_LEN_MIN: usize = 6;

/// Why a signal is not known from a tick on: a byte, kept as it is where a reader doesn't know it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GapCause(pub u8);

impl GapCause {
    /// The writer doesn't say.
    pub const NOT_KNOWN: Self = Self(0);
    /// The source recorded nothing: it paused, or lost data before it was stored.
    pub const NOT_RECORDED: Self = Self(1);
    /// Data that was recorded is missing.
    pub const LOST: Self = Self(2);
    /// A memory limit or a removal on purpose dropped it.
    pub const DROPPED: Self = Self(3);
}

/// One stretch of a signal in a chunk.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StretchEntry {
    /// The signal's number in its bank.
    pub signal: u32,
    /// Changes; 0 where the signal is not known from [Self::first] on.
    pub changes: u32,
    /// The tick of the first change, or where the gap starts.
    pub first: i64,
    /// The tick of the last change; [Self::first] for a gap.
    pub last: i64,
    /// The levels after any of the changes, on any wire.
    pub seen: LevelSet,
    /// Why the signal is not known, for a gap; [GapCause::NOT_KNOWN] else.
    pub cause: GapCause,
    /// Where its bytes start in the stretches column.
    pub(super) at: u32,
    pub(super) len: u32,
}

impl StretchEntry {
    /// Whether it says that the signal isn't known from its first tick on.
    pub fn is_gap(&self) -> bool {
        self.changes == 0
    }

    /// Its bytes in the stretches column; the directory's read checked that they are in it.
    pub(super) fn range(&self) -> Range<usize> {
        let at = crate::chunk::u32_len(self.at);
        at..at.saturating_add(crate::chunk::u32_len(self.len))
    }
}

/// Why a directory can't be read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DirectoryError {
    /// The column's bytes can't be had.
    Column(FrameError),
    /// The chunk is of a bank of other signals.
    Bank,
    /// The directory ends early, or bytes follow it.
    Length,
    /// A count, a signal, a length or a distance back is over its bound.
    Bound(BoundError),
    /// Stretch `stretch` is not one a writer writes: its times fall or leave the chunk, it holds levels that are
    /// none of its signal, or a gap says more than where it starts and why.
    Stretch { stretch: usize },
    /// The stretches unpack to more than [LEVELS_COST_MAX] bytes together, shared ones counted each time.
    Cost,
    /// The stretches hold another number of changes, another last tick or other bytes than the chunk.
    Totals,
}

impl core::fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Column(e) => write!(f, "{e}"),
            Self::Bank => write!(f, "a chunk of a bank of other signals"),
            Self::Length => write!(f, "a directory of another length than it says"),
            Self::Bound(e) => write!(f, "{e}"),
            Self::Stretch { stretch } => write!(f, "stretch {stretch} is out of range"),
            Self::Cost => write!(f, "stretches of more than {LEVELS_COST_MAX} bytes unpacked"),
            Self::Totals => write!(f, "stretches that don't add up to the chunk"),
        }
    }
}

impl core::error::Error for DirectoryError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Column(e) => Some(e),
            Self::Bound(e) => Some(e),
            _ => None,
        }
    }
}

/// What a chunk's head and columns say, which its directory must add up to.
#[derive(Copy, Clone, Debug)]
pub(super) struct Totals {
    pub(super) start: i64,
    pub(super) last: i64,
    pub(super) end: i64,
    pub(super) changes: u32,
    /// Bytes of the stretches column
    pub(super) bytes: usize,
}

/// The stretches of a chunk, by signal, those of one signal by time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directory {
    entries: Vec<StretchEntry>,
}

impl Directory {
    /// Every stretch, by signal, those of one signal by time.
    pub fn entries(&self) -> &[StretchEntry] {
        &self.entries
    }

    /// The stretches of signal `signal` by time: none where it doesn't change in the chunk.
    pub fn of_signal(&self, signal: u32) -> &[StretchEntry] {
        let from = self.entries.partition_point(|e| e.signal < signal);
        let rest = self.entries.get(from..).unwrap_or_default();
        let n = rest.partition_point(|e| e.signal == signal);
        rest.get(..n).unwrap_or_default()
    }

    /// Read the directory column of a chunk of a bank of `shape`.
    pub(super) fn read(
        codec: Codec,
        column: &[u8],
        shape: &BankShape,
        totals: Totals,
    ) -> Result<Self, DirectoryError> {
        let mut buf = Vec::new();
        let bytes =
            plain(codec, column, DIRECTORY_LEN_MAX, &mut buf).map_err(DirectoryError::Column)?;
        let (check, bytes) = bytes.split_first_chunk().ok_or(DirectoryError::Length)?;
        if u32::from_le_bytes(*check) != shape.check() {
            return Err(DirectoryError::Bank);
        }
        let mut r = Reader(bytes);
        let step = r.uvar().filter(|s| *s != 0).ok_or(DirectoryError::Length)?;
        let n = r
            .uvar_file()
            .ok_or(DirectoryError::Length)?
            .at_most(LEVELS_STRETCHES_MAX.min(bytes.len() / ENTRY_LEN_MIN))
            .map_err(DirectoryError::Bound)?;
        let mut entries = Vec::with_capacity(n);
        read_signals(&mut r, n, shape.signals().len(), &mut entries)?;
        read_changes(&mut r, &mut entries, shape, totals.changes)?;
        read_times(&mut r, &mut entries, step, totals)?;
        for (stretch, e) in entries.iter_mut().enumerate() {
            let bits = r.uvar().ok_or(DirectoryError::Length)?;
            e.seen = u16::try_from(bits)
                .ok()
                .and_then(LevelSet::from_bits)
                .filter(|s| (*s == LevelSet::EMPTY) == e.is_gap())
                .filter(|s| {
                    shape
                        .signal(e.signal)
                        .is_some_and(|of| s.is_within(of.alphabet.levels()))
                })
                .ok_or(DirectoryError::Stretch { stretch })?;
        }
        read_places(&mut r, &mut entries, totals.bytes)?;
        if r.0.is_empty() {
            Ok(Self { entries })
        } else {
            Err(DirectoryError::Length)
        }
    }
}

fn read_signals(
    r: &mut Reader<'_>,
    n: usize,
    signals: usize,
    entries: &mut Vec<StretchEntry>,
) -> Result<(), DirectoryError> {
    let mut signal = 0usize;
    for _ in 0..n {
        let more = r
            .uvar_file()
            .ok_or(DirectoryError::Length)?
            .below(signals.saturating_sub(signal))
            .map_err(DirectoryError::Bound)?;
        // below `signals`, at most BANK_SIGNALS_MAX
        signal = signal.saturating_add(more);
        entries.push(StretchEntry {
            signal: u32::try_from(signal).unwrap_or(u32::MAX),
            changes: 0,
            first: 0,
            last: 0,
            seen: LevelSet::EMPTY,
            cause: GapCause::NOT_KNOWN,
            at: 0,
            len: 0,
        });
    }
    Ok(())
}

fn read_changes(
    r: &mut Reader<'_>,
    entries: &mut [StretchEntry],
    shape: &BankShape,
    total: u32,
) -> Result<(), DirectoryError> {
    let mut sum = 0u64;
    let mut unpacked = 0usize;
    let mut before: Option<(u32, bool)> = None;
    for (stretch, e) in entries.iter_mut().enumerate() {
        let signal = shape.signal(e.signal);
        let signal = signal.ok_or(DirectoryError::Stretch { stretch })?;
        let n = r
            .uvar_file()
            .ok_or(DirectoryError::Length)?
            .at_most(signal.width.stretch_changes_max().min(STRETCH_CHANGES_MAX))
            .map_err(DirectoryError::Bound)?;
        sum = sum.saturating_add(wide(n));
        unpacked = unpacked
            .saturating_add(cost(signal).saturating_mul(n))
            .saturating_add(ENTRY_LEN_MAX);
        if unpacked > LEVELS_COST_MAX {
            return Err(DirectoryError::Cost);
        }
        e.changes = u32::try_from(n).unwrap_or(u32::MAX);
        // a gap goes on to the signal's next change: a second one says nothing
        if n == 0 && before == Some((e.signal, true)) {
            return Err(DirectoryError::Stretch { stretch });
        }
        before = Some((e.signal, n == 0));
    }
    if sum == u64::from(total) {
        Ok(())
    } else {
        Err(DirectoryError::Totals)
    }
}

fn read_times(
    r: &mut Reader<'_>,
    entries: &mut [StretchEntry],
    step: u64,
    totals: Totals,
) -> Result<(), DirectoryError> {
    // later by `steps`, at most the chunk's end
    let later = |from: i64, steps: u64| {
        steps
            .checked_mul(step)
            .and_then(|t| from.checked_add_unsigned(t))
            .filter(|t| *t <= totals.end)
    };
    let mut before: Option<(u32, i64)> = None;
    for (stretch, e) in entries.iter_mut().enumerate() {
        let from = before
            .filter(|(s, _)| *s == e.signal)
            .map_or(totals.start, |(_, last)| last);
        let steps = r.uvar().ok_or(DirectoryError::Length)?;
        e.first = later(from, steps).ok_or(DirectoryError::Stretch { stretch })?;
        // the last tick is read below: the next stretch's first counts from it, so both columns are walked at once
        before = Some((e.signal, e.first));
        e.last = e.first;
    }
    let mut shift: Option<(u32, u64)> = None;
    let mut latest = totals.start;
    for (stretch, e) in entries.iter_mut().enumerate() {
        let bad = DirectoryError::Stretch { stretch };
        let moved = shift.filter(|(s, _)| *s == e.signal).map_or(0, |(_, t)| t);
        let steps = r.uvar().ok_or(DirectoryError::Length)?;
        e.first = e
            .first
            .checked_add_unsigned(moved)
            .filter(|t| *t <= totals.end)
            .ok_or(bad)?;
        e.last = later(e.first, steps).ok_or(bad)?;
        if e.is_gap() && steps != 0 {
            return Err(bad);
        }
        if !e.is_gap() {
            latest = latest.max(e.last);
        }
        let own = e.last.wrapping_sub(e.first).cast_unsigned();
        shift = Some((e.signal, moved.checked_add(own).ok_or(bad)?));
    }
    if latest == totals.last {
        Ok(())
    } else {
        Err(DirectoryError::Totals)
    }
}

fn read_places(
    r: &mut Reader<'_>,
    entries: &mut [StretchEntry],
    column: usize,
) -> Result<(), DirectoryError> {
    let mut own: Vec<(u32, u32)> = Vec::new();
    let mut at = 0usize;
    for (stretch, e) in entries.iter_mut().enumerate() {
        let place = r.uvar().ok_or(DirectoryError::Length)?;
        let half = FromFile::new(place >> 1);
        if e.is_gap() {
            e.cause = u8::try_from(place)
                .map(GapCause)
                .ok()
                .ok_or(DirectoryError::Stretch { stretch })?;
            continue;
        }
        (e.at, e.len) = if place & 1 == 1 {
            let back = half.below(own.len()).map_err(DirectoryError::Bound)?;
            own.iter()
                .rev()
                .nth(back)
                .copied()
                .ok_or(DirectoryError::Stretch { stretch })?
        } else {
            let left = column.saturating_sub(at);
            let len = half.within(left).map_err(DirectoryError::Bound)?;
            let place = u32::try_from(at)
                .ok()
                .zip(u32::try_from(len).ok().filter(|n| *n != 0))
                .ok_or(DirectoryError::Stretch { stretch })?;
            at = at.saturating_add(len);
            own.push(place);
            place
        };
    }
    if at == column {
        Ok(())
    } else {
        Err(DirectoryError::Totals)
    }
}

/// A stretch to write into a directory, its place as the column says it.
#[derive(Copy, Clone, Debug)]
pub(super) struct Row {
    pub(super) signal: u32,
    pub(super) changes: u32,
    pub(super) first: i64,
    pub(super) last: i64,
    pub(super) seen: LevelSet,
    pub(super) place: u64,
}

/// Append the directory of `rows`, by signal and time, in a chunk of the bank of `check` that starts at `start`.
pub(super) fn encode(rows: &[Row], start: i64, check: u32, out: &mut Vec<u8>) {
    let ticks = || {
        rows.iter().scan(None, move |before, r| {
            let from = before
                .filter(|(s, _)| *s == r.signal)
                .map_or(start, |(_, last): (u32, i64)| last);
            *before = Some((r.signal, r.last));
            Some((
                r.first.wrapping_sub(from).cast_unsigned(),
                r.last.wrapping_sub(r.first).cast_unsigned(),
            ))
        })
    };
    let step = ticks()
        .fold(0, |s, (first, last)| gcd(gcd(s, first), last))
        .max(1);
    out.clear();
    out.extend_from_slice(&check.to_le_bytes());
    push_uvar(out, step);
    push_uvar(out, wide(rows.len()));
    let mut before = 0;
    for r in rows {
        push_uvar(out, u64::from(r.signal.saturating_sub(before)));
        before = r.signal;
    }
    for r in rows {
        push_uvar(out, u64::from(r.changes));
    }
    ticks().for_each(|(first, _)| push_uvar(out, first.checked_div(step).unwrap_or(0)));
    ticks().for_each(|(_, last)| push_uvar(out, last.checked_div(step).unwrap_or(0)));
    for r in rows {
        push_uvar(out, u64::from(r.seen.bits()));
    }
    for r in rows {
        push_uvar(out, r.place);
    }
}

pub(super) fn gcd(mut a: u64, mut b: u64) -> u64 {
    while let Some(r) = a.checked_rem(b) {
        (a, b) = (b, r);
    }
    a
}
