//! Rows of an index block whose length its head states: the directory's lists, the page rows, the stretch rows.
//!
//! A row is at least as long as this build's row of its kind, the size of its layout ([wire](super::wire)); a later
//! writer's longer row holds new fields after them, and a reader reads its layout's bytes in place. A head stating
//! a shorter row is refused before any row is read ([IndexBlock::read_head](super::IndexBlock::read_head)).

use core::marker::PhantomData;

use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::{DIR_AT, ENTRY_LEN, LIST_LEN, PAGE_LEN, STRETCH_LEN};
use crate::CRC_LEN;

/// How long an index block's fixed part and rows are, as its head states them.
///
/// A writer writes [Self::WRITTEN]; a later writer's longer rows, with bytes past this build's fields, are what
/// [write_index_as](super::write_index_as) writes to test a reader with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RowLens {
    /// Where the directory starts: the block header and the fixed part, at least [DIR_AT].
    pub dir_at: usize,
    /// Bytes of an entry, at least [ENTRY_LEN].
    pub entry: usize,
    /// Bytes of a directory list, at least [LIST_LEN].
    pub list: usize,
    /// Bytes of a page row, at least [PAGE_LEN].
    pub page: usize,
    /// Bytes of a stretch row, at least [STRETCH_LEN].
    pub stretch: usize,
    /// The byte past this build's fields in the fixed part and every row: zero as this build writes them.
    pub fill: u8,
}

impl RowLens {
    /// The lengths this build writes.
    pub const WRITTEN: Self = Self {
        dir_at: DIR_AT,
        entry: ENTRY_LEN,
        list: LIST_LEN,
        page: PAGE_LEN,
        stretch: STRETCH_LEN,
        fill: 0,
    };

    /// Bytes of a checkpoint with `entries`; saturating.
    pub(super) const fn checkpoint_len(&self, entries: usize) -> usize {
        self.dir_at
            .saturating_add(CRC_LEN)
            .saturating_add(entries.saturating_mul(self.entry))
    }

    /// Bytes of a final index with `entries`, `lists` directory lists, `pages` page rows and `stretches` stretch
    /// rows; saturating.
    pub(super) const fn final_len(
        &self,
        entries: usize,
        lists: usize,
        pages: usize,
        stretches: usize,
    ) -> usize {
        self.dir_at
            .saturating_add(CRC_LEN)
            .saturating_add(lists.saturating_mul(self.list))
            .saturating_add(pages.saturating_mul(self.page))
            .saturating_add(stretches.saturating_mul(self.stretch))
            .saturating_add(entries.saturating_mul(self.entry))
    }
}

/// Put `row` at the start of `slot` and [RowLens::fill] after it.
pub(super) fn put_row(slot: &mut [u8], row: &[u8], fill: u8) {
    for (i, d) in slot.iter_mut().enumerate() {
        *d = row.get(i).copied().unwrap_or(fill);
    }
}

/// Rows `stride` bytes apart in `bytes`, each read in place by its first `size_of::<T>()` bytes.
pub(super) struct Rows<'b, T> {
    bytes: &'b [u8],
    /// At least `size_of::<T>()`: a head refuses a shorter one, so no row reads short
    stride: usize,
    row: PhantomData<T>,
}

impl<T> Clone for Rows<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Rows<'_, T> {}

impl<T> core::fmt::Debug for Rows<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Rows")
            .field("bytes", &self.bytes)
            .field("stride", &self.stride)
            .finish()
    }
}

impl<'b, T: FromBytes + KnownLayout + Immutable + Unaligned + 'b> Rows<'b, T> {
    /// The rows in `bytes`, `stride` bytes each: none when `stride` is below the row's size.
    pub(super) fn new(bytes: &'b [u8], stride: usize) -> Self {
        Self {
            bytes,
            stride,
            row: PhantomData,
        }
    }

    /// Bytes from one row's start to the next's.
    pub(super) fn stride(&self) -> usize {
        self.stride
    }

    /// Rows held: none below `size_of::<T>()` bytes a row.
    pub(super) fn count(&self) -> usize {
        if self.stride < size_of::<T>() {
            return 0;
        }
        self.bytes.len().checked_div(self.stride).unwrap_or(0)
    }

    /// Row `i`; None past the last.
    pub(super) fn get(&self, i: usize) -> Option<&'b T> {
        if i >= self.count() {
            return None;
        }
        let at = i.checked_mul(self.stride)?;
        row(self.bytes.get(at..)?)
    }

    /// Rows `from..to`; None past the last.
    pub(super) fn slice(&self, from: usize, to: usize) -> Option<Self> {
        if from > to || to > self.count() {
            return None;
        }
        let bytes = self
            .bytes
            .get(from.checked_mul(self.stride)?..to.checked_mul(self.stride)?)?;
        Some(Self::new(bytes, self.stride))
    }

    /// Every row, in order.
    pub(super) fn iter(self) -> impl Iterator<Item = &'b T> + 'b {
        let rows = self.count();
        let (bytes, stride) = (self.bytes, self.stride.max(1));
        bytes.chunks_exact(stride).take(rows).filter_map(row)
    }

    /// Rows at the start for which `pred` holds, `pred` holding for a prefix of the rows, by binary search.
    pub(super) fn partition_point(&self, pred: impl Fn(&T) -> bool) -> usize {
        let (mut lo, mut hi) = (0usize, self.count());
        while lo < hi {
            let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
            if self.get(mid).is_some_and(&pred) {
                lo = mid.saturating_add(1);
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The row whose key `key` gives is `want`, by binary search over rows ascending by key.
    pub(super) fn find<K: Ord>(&self, want: &K, key: impl Fn(&T) -> K) -> Option<usize> {
        let (mut lo, mut hi) = (0usize, self.count());
        while lo < hi {
            // lo < hi: the midpoint is below hi, a row held
            let mid = lo.checked_add(hi.checked_sub(lo)? / 2)?;
            match key(self.get(mid)?).cmp(want) {
                core::cmp::Ordering::Less => lo = mid.checked_add(1)?,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }
}

impl<'b, T: FromBytes + KnownLayout + Immutable + Unaligned + 'b> Default for Rows<'b, T> {
    fn default() -> Self {
        Self::new(&[], size_of::<T>())
    }
}

/// The row at the start of `bytes`, in place; None when they are shorter.
pub(super) fn row<T: FromBytes + KnownLayout + Immutable + Unaligned>(bytes: &[u8]) -> Option<&T> {
    T::ref_from_prefix(bytes).ok().map(|(r, _)| r)
}

#[cfg(test)]
mod tests {
    use super::Rows;

    #[test]
    fn longer_rows_read_by_their_first_bytes() {
        let bytes: Vec<u8> = (0..12).collect();
        let rows = Rows::<[u8; 2]>::new(&bytes, 3);
        assert_eq!(rows.count(), 4);
        assert_eq!(rows.get(1), Some(&[3, 4]));
        assert_eq!(rows.get(4), None);
        let all: Vec<_> = rows.iter().copied().collect();
        assert_eq!(all, [[0, 1], [3, 4], [6, 7], [9, 10]]);
        let s = rows.slice(1, 3).unwrap();
        assert_eq!(s.iter().copied().collect::<Vec<_>>(), [[3, 4], [6, 7]]);
        assert!(rows.slice(3, 5).is_none());
        assert_eq!(rows.find(&6, |r| r[0]), Some(2));
        assert_eq!(rows.find(&5, |r| r[0]), None);
        assert_eq!(rows.partition_point(|r| r[0] <= 6), 3);
    }

    #[test]
    fn rows_shorter_than_known_read_as_none() {
        let bytes = [0u8; 12];
        let rows = Rows::<[u8; 4]>::new(&bytes, 3);
        assert_eq!(rows.count(), 0);
        assert_eq!(rows.get(0), None);
        assert_eq!(rows.iter().count(), 0);
    }
}
