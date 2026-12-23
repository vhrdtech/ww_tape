//! The track rows of a piece's closes over a chain of short ones ([ShortClose]).
//!
//! A piece written on after its close closes again, and every close says where each of its tracks stands. Rows of
//! tracks that nothing was written to since are not repeated: a short close names an earlier close, its base, and
//! holds the rows that changed after it. The closes are numbered from the last full one, 0. The base of close `n` is
//! `n` less the largest power of [RADIX] that divides it: 17 rests on 16, 16 on 0, 33 on 32 and 32 on 16. So a walk
//! from any close to the full one meets at most [RADIX] - 1 closes for each hexadecimal digit of `n`, and a row is
//! repeated once for each digit.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::{Close, OwnerId, ShortClose, TrackRange};
use crate::TrackId;

/// Bits of a digit of a close's number: 4, so [RADIX] is 16.
const DIGIT_BITS: u32 = 4;
/// Short closes that rest on one close at most, each on the one before it, before one rests further back.
#[cfg(test)]
const RADIX: u32 = 1 << DIGIT_BITS;

/// The number of the close that close `n` rests on; None for 0, a full close.
pub(crate) const fn base_of(n: u32) -> Option<u32> {
    if n == 0 {
        return None;
    }
    let digits = n.trailing_zeros() / DIGIT_BITS;
    // the lowest digit that isn't 0 starts below bit 32
    match 1u32.checked_shl(digits.saturating_mul(DIGIT_BITS)) {
        Some(one) => n.checked_sub(one),
        None => None,
    }
}

/// The track a row is of.
type Ident = (TrackId, OwnerId);

/// Where every track of a piece stands at one of its closes, and since which close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloseRows {
    /// The closes the newest rests on and that one, oldest first: the number and offset of each. Never empty.
    chain: Vec<(u32, u64)>,
    /// Each track's row, with the number of the oldest close known to hold it as it is
    rows: BTreeMap<Ident, (TrackRange, u32)>,
}

impl CloseRows {
    /// The rows of the full close at `at`.
    pub(crate) fn full(at: u64, rows: impl IntoIterator<Item = TrackRange>) -> Self {
        Self {
            chain: alloc::vec![(0, at)],
            rows: rows.into_iter().map(|r| (ident(&r), (r, 0))).collect(),
        }
    }

    /// Go on with the close record `close` at `at` whose rows are `rows`: the next one of the piece. False when it
    /// rests on a close these rows don't go back to, or states another count of tracks: they then stand for nothing.
    #[must_use]
    pub(crate) fn take(
        &mut self,
        at: u64,
        close: &Close,
        rows: impl IntoIterator<Item = TrackRange>,
    ) -> bool {
        if self.chain.last().is_some_and(|(_, last)| *last == at) {
            return true;
        }
        let Some(short) = close.short else {
            *self = Self::full(at, rows);
            return true;
        };
        let Some(kept) = self
            .chain
            .iter()
            .position(|c| Some(c.0) == base_of(short.number) && c.1 == short.base)
        else {
            return false;
        };
        self.chain.truncate(kept.saturating_add(1));
        self.chain.push((short.number, at));
        for r in rows {
            self.rows.insert(ident(&r), (r, short.number));
        }
        self.holds(&short)
    }

    fn holds(&self, short: &ShortClose) -> bool {
        u32::try_from(self.rows.len()) == Ok(short.tracks)
    }

    /// The short close that goes on from these rows to `now`, and the rows it holds: those of `now` that are new or
    /// changed since its base. None when only a full close can: a track has no row any more, or the numbers are used
    /// up.
    pub(crate) fn short_to(&self, now: &[TrackRange]) -> Option<(ShortClose, Vec<TrackRange>)> {
        let number = self.chain.last()?.0.checked_add(1)?;
        let base = base_of(number)?;
        let at = self.chain.iter().find(|c| c.0 == base)?.1;
        let mut known = 0usize;
        let mut changed = Vec::new();
        for r in now {
            let held = self.rows.get(&ident(r));
            known = known.saturating_add(usize::from(held.is_some()));
            if held.is_none_or(|(old, since)| *since > base || old != r) {
                changed.push(*r);
            }
        }
        let short = ShortClose {
            base: at,
            number,
            tracks: u32::try_from(now.len()).ok()?,
        };
        (known == self.rows.len()).then_some((short, changed))
    }

    /// The rows, ascending id then owner.
    #[cfg(feature = "std")]
    pub(crate) fn rows(&self) -> impl Iterator<Item = TrackRange> + '_ {
        self.rows.values().map(|(r, _)| *r)
    }
}

/// The rows of a close gathered from it back to the full close it goes back to.
#[cfg(feature = "std")]
pub(crate) struct Gathered {
    /// Newest first
    chain: Vec<(u32, u64)>,
    rows: BTreeMap<Ident, (TrackRange, u32)>,
    newest: ShortClose,
    /// The close to take next: its number and offset
    next: Option<(u32, u64)>,
}

#[cfg(feature = "std")]
impl Gathered {
    /// Start from the short close `short` at `at` in the piece, whose own rows are `rows`.
    pub(crate) fn from(at: u64, short: ShortClose, rows: &[TrackRange]) -> Self {
        Self {
            chain: alloc::vec![(short.number, at)],
            rows: rows
                .iter()
                .map(|r| (ident(r), (*r, short.number)))
                .collect(),
            newest: short,
            next: base_of(short.number).map(|n| (n, short.base)),
        }
    }

    /// Where the close to take next is in the piece; None once the full one is taken.
    pub(crate) fn next(&self) -> Option<u64> {
        self.next.map(|(_, at)| at)
    }

    /// Take the close `close` that lies at [Self::next], with its rows. False when it is not the close named: of
    /// another number, or resting on one that doesn't lie before it.
    #[must_use]
    pub(crate) fn take(
        &mut self,
        close: &Close,
        rows: impl IntoIterator<Item = TrackRange>,
    ) -> bool {
        let Some((number, at)) = self.next.take() else {
            return false;
        };
        let next = match close.short {
            None if number == 0 => None,
            Some(s) if s.number == number && s.base < at => base_of(number).map(|n| (n, s.base)),
            _ => return false,
        };
        self.next = next;
        self.chain.push((number, at));
        for r in rows {
            // the rows of the closes after this one are newer
            self.rows.entry(ident(&r)).or_insert((r, number));
        }
        true
    }

    /// The rows, once the full close is taken and they are as many as the newest close says.
    pub(crate) fn whole(mut self) -> Option<CloseRows> {
        self.chain.reverse();
        let rows = CloseRows {
            chain: self.chain,
            rows: self.rows,
        };
        (self.next.is_none() && rows.holds(&self.newest)).then_some(rows)
    }
}

fn ident(r: &TrackRange) -> Ident {
    (r.track_id, r.owner)
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
