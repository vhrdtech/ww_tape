//! The numbers of the tracks a piece head has no row for any more ([EndedNumbers]): each ended for good and lay in no
//! piece of the chain when its row went.
//!
//! A head holds them as ranges, 8 bytes each, after its track rows: the first and the last number, u32 each, ascending,
//! two that touch joined. A track number in a range stays used: no later track gets it, and a reader tells a track left
//! out from one that never had records.

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::TrackNum;
use crate::bytes::le_u32;
use crate::index::IndexError;

/// Most ranges of ended numbers one piece head holds ([EndedNumbers]): 4096, 32 KiB.
///
/// A writer keeps the row of a track whose number would make one more; a reader refuses a head stating more.
pub const ENDED_RANGES_MAX: usize = 4096;
/// Bytes of a range in a piece head.
pub(super) const ENDED_RANGE_LEN: usize = 8;

/// A run of ended track numbers, both ends in it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EndedRange {
    /// Its first number.
    pub first: TrackNum,
    /// Its last number.
    pub last: TrackNum,
}

/// The ranges a piece head block holds, read in place: ascending, no two that touch.
#[derive(Copy, Clone, Debug)]
pub(super) struct RangeRows<'b>(&'b [[u8; ENDED_RANGE_LEN]]);

impl<'b> RangeRows<'b> {
    /// The ranges in `bytes`. Refused when one holds number 0 or ends before it starts, or when two are out of order
    /// or touch.
    pub(super) fn read(bytes: &'b [u8]) -> Result<Self, IndexError> {
        let rows = Self(bytes.as_chunks().0);
        let mut after = Some(0u32);
        for (first, last) in rows.0.iter().map(numbers) {
            if after.is_none_or(|a| first <= a) || first > last {
                return Err(IndexError::Invalid("ranges of ended tracks out of order"));
            }
            after = last.checked_add(1);
        }
        Ok(rows)
    }

    /// The ranges, ascending.
    pub(super) fn iter(self) -> impl Iterator<Item = EndedRange> + 'b {
        self.0.iter().map_while(|r| {
            let (first, last) = numbers(r);
            Some(EndedRange {
                first: TrackNum::try_new(first)?,
                last: TrackNum::try_new(last)?,
            })
        })
    }

    /// Whether `number` lies in one.
    pub(super) fn contains(self, number: u32) -> bool {
        let after = self.0.partition_point(|r| numbers(r).0 <= number);
        let at = after.checked_sub(1).and_then(|i| self.0.get(i));
        at.is_some_and(|r| number <= numbers(r).1)
    }
}

/// The first and the last number of a range's bytes.
fn numbers(row: &[u8; ENDED_RANGE_LEN]) -> (u32, u32) {
    let at = |at| le_u32(row, at).unwrap_or_default();
    (at(0), at(4))
}

/// The track numbers a piece head keeps as used without a row: of tracks ended for good
/// ([TapeWriter::end_tracks](crate::TapeWriter::end_tracks)) that no piece of the chain held when their rows went.
///
/// At most [ENDED_RANGES_MAX] ranges, ascending, no two that touch.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndedNumbers {
    ranges: Vec<EndedRange>,
}

#[cfg(feature = "alloc")]
impl EndedNumbers {
    /// None.
    pub const fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    /// The ranges, ascending.
    pub fn ranges(&self) -> &[EndedRange] {
        &self.ranges
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Whether `number` is one of them.
    pub fn contains(&self, number: TrackNum) -> bool {
        let after = self.ranges.partition_point(|r| r.first <= number);
        after
            .checked_sub(1)
            .and_then(|i| self.ranges.get(i))
            .is_some_and(|r| number <= r.last)
    }

    /// Add `number`; false, and nothing added, when that would make more than [ENDED_RANGES_MAX] ranges.
    #[must_use = "a number not added keeps its row"]
    pub fn insert(&mut self, number: TrackNum) -> bool {
        let touches = |n: Option<u32>| {
            n.and_then(TrackNum::try_new)
                .is_some_and(|n| self.contains(n))
        };
        let n = number.get();
        let joins = self.contains(number) || touches(n.checked_sub(1)) || touches(n.checked_add(1));
        if !joins && self.ranges.len() >= ENDED_RANGES_MAX {
            return false;
        }
        self.add(EndedRange {
            first: number,
            last: number,
        });
        true
    }

    /// Add the numbers of `range`, whatever the count of ranges.
    pub(crate) fn add(&mut self, range: EndedRange) {
        // those that overlap or touch it, one with it
        let from =
            (self.ranges).partition_point(|r| r.last.get().saturating_add(1) < range.first.get());
        let to =
            (self.ranges).partition_point(|r| r.first.get() <= range.last.get().saturating_add(1));
        let joined = self.ranges.get(from..to).unwrap_or_default();
        let one = EndedRange {
            first: joined
                .first()
                .map_or(range.first, |r| r.first.min(range.first)),
            last: joined.last().map_or(range.last, |r| r.last.max(range.last)),
        };
        self.ranges.splice(from..to.max(from), [one]);
    }

    /// The ranges `rows` of a head.
    pub(super) fn of(rows: RangeRows<'_>) -> Self {
        Self {
            ranges: rows.iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeSet;

    fn bytes(ranges: &[(u32, u32)]) -> Vec<u8> {
        let numbers = ranges.iter().flat_map(|(first, last)| [*first, *last]);
        numbers.flat_map(u32::to_le_bytes).collect()
    }

    /// Numbers added in any order give the ranges of the set, and each is found again.
    #[test]
    fn numbers_make_the_ranges_of_their_set() {
        let mut ended = EndedNumbers::new();
        let mut set = BTreeSet::new();
        let mut n = 1u32;
        for _ in 0..600 {
            n = n * 75 % 509 + 1;
            assert!(ended.insert(TrackNum::new(n)));
            set.insert(n);
            for k in 1..=511 {
                assert_eq!(ended.contains(TrackNum::new(k)), set.contains(&k), "{k}");
            }
            let pairs: Vec<_> = (ended.ranges().iter())
                .map(|r| (r.first.get(), r.last.get()))
                .collect();
            let written = bytes(&pairs);
            let rows = RangeRows::read(&written).unwrap();
            assert_eq!(EndedNumbers::of(rows), ended);
            assert!((0..=511).all(|k| rows.contains(k) == set.contains(&k)));
        }
        assert!(ended.ranges().len() > 1);
    }

    /// At the most ranges a number that touches one is taken, and any other is refused.
    #[test]
    fn a_number_past_the_most_ranges_is_refused() {
        let mut ended = EndedNumbers::new();
        for k in 0..ENDED_RANGES_MAX {
            assert!(ended.insert(TrackNum::new(u32::try_from(k * 3 + 1).unwrap())));
        }
        let full = ended.clone();
        assert!(!ended.insert(TrackNum::new(1_000_000)));
        assert_eq!(ended, full);
        assert!(ended.insert(TrackNum::new(2)));
        assert!(ended.insert(TrackNum::new(3)));
        assert_eq!(ended.ranges().len(), ENDED_RANGES_MAX - 1);
        assert!(ended.insert(TrackNum::new(1_000_000)));
    }

    /// Ranges out of order, touching or turned round are refused, and so is number 0.
    #[test]
    fn ranges_not_apart_are_refused() {
        let max = u32::MAX;
        assert!(RangeRows::read(&bytes(&[(1, 2), (4, max)])).is_ok());
        for bad in [
            [(1, 2), (3, 3)],
            [(5, 6), (1, 2)],
            [(2, 1), (4, 4)],
            [(1, max), (2, 2)],
            [(0, 1), (4, 4)],
        ] {
            assert!(RangeRows::read(&bytes(&bad)).is_err(), "{bad:?}");
        }
    }
}
