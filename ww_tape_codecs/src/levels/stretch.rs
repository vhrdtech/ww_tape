//! One stretch: up to [STRETCH_CHANGES_MAX] changes of one signal, coded alone.
//!
//! What is said beside it ([Stretch]) is not in its bytes: the signal's width, the changes n, the first and the last
//! tick and the levels seen.
//!
//! ```text
//! u8    bits 0..2 the form of the times; bits 2..4 the planes held: 0 none, 1 value, 2 value and other, 3 all four;
//!       bit 4 with no plane the level of the first change; the rest 0
//! u8    with a plane only: the form of each plane, 2 bits each, value in the low ones; those of planes not held 0
//! ...   the times
//! ...   each plane held
//! ```
//!
//! With no plane the signal is one wire and every change turns it between 0 and 1, from the level bit 4 gives.
//!
//! The times are the ticks after the first; none of them for one change:
//!
//! ```text
//! 0 steady     uvar step: every gap is step ticks, 0 where all changes are at one tick
//! 1 gaps       uvar step, then n - 1 uvars: each gap in steps
//! 2 gaps, lz4  uvar step, uvar length, the uvars of form 1 as one lz4 block
//! 3 marks      uvar step, then a bit per step from the first tick to the last, LSB first: bit i is a change i + 1
//!              steps after the first. No two changes at one tick
//! ```
//!
//! A plane, `width` bits a change, wire 0 the lowest:
//!
//! ```text
//! 0 zero         no bytes
//! 1 packed       up to 64 wires: width bits a change back to back, LSB first; above: whole bytes a change
//! 2 lz4          uvar length, whole bytes a change as one lz4 block
//! 3 differences  2 to 64 wires, per 128 changes: the first value and the least difference, whole bytes each; a u8
//!                width w; each difference to the next value less the least, w bits, LSB first. All modulo 2^width
//! ```
//!
//! An encoder writes the smallest form, the first of equals in the order packed, lz4, differences and gaps, lz4,
//! marks.

use alloc::vec::Vec;

use super::{LevelSet, LevelsError, Planes, STRETCH_CHANGES_MAX, SignalWidth, Strength};
use super::{ticks, values};
use crate::BoundError;
use crate::varint::Reader;

/// Planes held by header number: none, value, value and other, all four.
const PLANES: [usize; 4] = [0, 1, 2, 4];

/// `n` as a u64.
pub(super) fn wide(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Why a stretch can't be coded or read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StretchError {
    /// No change, or more than the signal's stretches hold ([SignalWidth::stretch_changes_max]).
    Count,
    /// The ticks fall, or are not those the stretch's first and last tick say.
    Ticks,
    /// The levels are none the signal takes, or not one per tick.
    Levels(LevelsError),
    /// The levels are not those the stretch says it holds.
    Seen,
    /// The bytes end early.
    Short,
    /// Bytes after the stretch's last.
    Trailing,
    /// A form, or a header bit, no stretch of this kind takes.
    Form,
    /// A length is over the bytes in hand.
    Bound(BoundError),
    /// An lz4 block doesn't decode to the length it must.
    Lz4,
}

impl core::fmt::Display for StretchError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Count => write!(f, "a number of changes no stretch of the signal holds"),
            Self::Ticks => write!(f, "ticks that fall or are not the stretch's"),
            Self::Levels(e) => write!(f, "{e}"),
            Self::Seen => write!(f, "other levels than the stretch says it holds"),
            Self::Short => write!(f, "the stretch ends early"),
            Self::Trailing => write!(f, "bytes after the stretch"),
            Self::Form => write!(f, "a form no stretch takes"),
            Self::Bound(e) => write!(f, "{e}"),
            Self::Lz4 => write!(f, "an lz4 block of another length, or malformed"),
        }
    }
}

impl core::error::Error for StretchError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Levels(e) => Some(e),
            Self::Bound(e) => Some(e),
            _ => None,
        }
    }
}

/// What is said of a stretch beside its bytes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub width: SignalWidth,
    /// Changes, 1 and up.
    pub changes: usize,
    /// The tick of the first change.
    pub first: i64,
    /// The tick of the last change.
    pub last: i64,
    /// The levels on any wire after any of the changes.
    pub seen: LevelSet,
}

/// Codes stretches, its buffers used again.
#[derive(Default, Debug)]
pub struct StretchEncoder {
    raw: Vec<u8>,
    packed: Vec<u8>,
}

impl StretchEncoder {
    /// Append the stretch of the changes at `ticks` to `levels` to `out`; an error appends nothing.
    pub fn encode(
        &mut self,
        width: SignalWidth,
        ticks: &[i64],
        levels: Planes<'_>,
        out: &mut Vec<u8>,
    ) -> Result<Stretch, StretchError> {
        let (Some(first), Some(last)) = (ticks.first(), ticks.last()) else {
            return Err(StretchError::Count);
        };
        if ticks.len() > width.stretch_changes_max() {
            return Err(StretchError::Count);
        }
        if !ticks.is_sorted() {
            return Err(StretchError::Ticks);
        }
        if levels.value.len() != ticks.len().saturating_mul(width.words()) {
            return Err(StretchError::Levels(LevelsError::PlaneLength));
        }
        let seen = levels.check(width).map_err(StretchError::Levels)?;
        let at = out.len();
        let toggles = width == SignalWidth::ONE
            && seen.is_within(LevelSet::TWO)
            && levels
                .value
                .iter()
                .zip(levels.value.iter().skip(1))
                .all(|(a, b)| a != b);
        let planes: u8 = if toggles {
            0
        } else if seen.is_within(LevelSet::TWO) {
            1
        } else if seen.is_within(LevelSet::FOUR) {
            2
        } else {
            3
        };
        let start = u8::from(toggles && levels.value.first() == Some(&1));
        out.push(0);
        if planes != 0 {
            out.push(0);
        }
        let times = ticks::encode(ticks, out, &mut self.raw, &mut self.packed);
        let mut forms = 0u8;
        let held = PLANES.get(usize::from(planes)).copied().unwrap_or(0);
        for (shift, plane) in [0u8, 2, 4, 6]
            .into_iter()
            .zip(levels.by_number())
            .take(held)
        {
            let form = plane.map_or(0, |p| {
                values::encode(width, p, out, &mut self.raw, &mut self.packed)
            });
            forms |= form << shift;
        }
        if let Some(h) = out.get_mut(at) {
            *h = times | planes << 2 | start << 4;
        }
        if planes != 0
            && let Some(h) = at.checked_add(1).and_then(|i| out.get_mut(i))
        {
            *h = forms;
        }
        Ok(Stretch {
            width,
            changes: ticks.len(),
            first: *first,
            last: *last,
            seen,
        })
    }
}

/// The changes of one stretch, unpacked: ticks and planes of words, its buffers used again.
#[derive(Default, Debug)]
pub struct StretchBuf {
    ticks: Vec<i64>,
    planes: [Vec<u64>; 4],
    /// Planes held: 1, 2 or 4
    held: usize,
    raw: Vec<u8>,
}

impl StretchBuf {
    /// The tick of each change, ascending; two may be equal.
    pub fn ticks(&self) -> &[i64] {
        &self.ticks
    }

    /// The level after each change.
    pub fn levels(&self) -> Planes<'_> {
        let [value, other, weak, special] = &self.planes;
        Planes {
            value,
            other: (self.held > 1).then_some(other),
            strength: (self.held > 2).then_some(Strength { weak, special }),
        }
    }

    /// Drop the changes held.
    pub fn clear(&mut self) {
        self.ticks.clear();
        self.planes.iter_mut().for_each(Vec::clear);
        self.held = 0;
    }

    /// Read the stretch `bytes`, all of them, as `s` says it is; replaces the changes held. After an error none are.
    pub fn read(&mut self, s: &Stretch, bytes: &[u8]) -> Result<(), StretchError> {
        let read = self.read_all(s, bytes);
        if read.is_err() {
            self.clear();
        }
        read
    }

    fn read_all(&mut self, s: &Stretch, bytes: &[u8]) -> Result<(), StretchError> {
        self.clear();
        if s.changes == 0 || s.changes > s.width.stretch_changes_max() {
            return Err(StretchError::Count);
        }
        const { assert!(STRETCH_CHANGES_MAX <= 1 << 16, "a stretch is small") };
        let mut r = Reader(bytes);
        let [head] = *r.take(1).ok_or(StretchError::Short)? else {
            return Err(StretchError::Short);
        };
        let held = PLANES.get(usize::from(head >> 2 & 3)).copied().unwrap_or(0);
        let start = head >> 4;
        if start > 1 || (held != 0 && start != 0) || (held == 0 && s.width != SignalWidth::ONE) {
            return Err(StretchError::Form);
        }
        let forms = match held {
            0 => 0,
            _ => r
                .take(1)
                .and_then(|b| b.first().copied())
                .ok_or(StretchError::Short)?,
        };
        let times = (s.changes, s.first, s.last);
        ticks::decode(head & 3, &mut r, times, &mut self.ticks, &mut self.raw)?;
        for (i, plane) in self.planes.iter_mut().enumerate() {
            let form = u8::try_from(i)
                .ok()
                .and_then(|i| i.checked_mul(2))
                .and_then(|shift| forms.checked_shr(u32::from(shift)))
                .unwrap_or(0)
                & 3;
            if i < held {
                values::decode(form, s.width, s.changes, &mut r, plane, &mut self.raw)?;
            } else if form != 0 {
                return Err(StretchError::Form);
            }
        }
        if !r.0.is_empty() {
            return Err(StretchError::Trailing);
        }
        if held == 0 {
            let mut level = u64::from(start) ^ 1;
            let [value, ..] = &mut self.planes;
            value.extend(
                core::iter::repeat_with(|| {
                    level ^= 1;
                    level
                })
                .take(s.changes),
            );
        }
        self.held = held.max(1);
        let seen = self.levels().check(s.width).map_err(StretchError::Levels)?;
        if seen == s.seen {
            Ok(())
        } else {
            Err(StretchError::Seen)
        }
    }
}
