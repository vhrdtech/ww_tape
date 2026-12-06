//! Rows of an index block whose length its head states: the directory's tracks, the page rows, the stretch rows.
//!
//! A row is at least as long as this build's row of its kind, `N` bytes; a later writer's longer row holds new
//! fields after them, and a reader reads its first `N` bytes. A head stating a shorter row is refused before any
//! row is read ([IndexBlock::read_head](super::IndexBlock::read_head)).

use super::{DIR_AT, ENTRY_LEN, PAGE_LEN, STRETCH_LEN, TRACK_LEN};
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
    /// Bytes of a directory track, at least [TRACK_LEN].
    pub track: usize,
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
        track: TRACK_LEN,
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

    /// Bytes of a final index with `entries`, `tracks` directory tracks, `pages` page rows and `stretches` stretch
    /// rows; saturating.
    pub(super) const fn final_len(
        &self,
        entries: usize,
        tracks: usize,
        pages: usize,
        stretches: usize,
    ) -> usize {
        self.dir_at
            .saturating_add(CRC_LEN)
            .saturating_add(tracks.saturating_mul(self.track))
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

/// Rows `stride` bytes apart in `bytes`, each read by its first `N` bytes.
#[derive(Copy, Clone, Debug)]
pub(super) struct Rows<'b, const N: usize> {
    bytes: &'b [u8],
    /// At least `N`: a head refuses a shorter one, so no row reads short
    stride: usize,
}

impl<'b, const N: usize> Rows<'b, N> {
    /// The rows in `bytes`, `stride` bytes each: none when `stride` is below `N`.
    pub(super) fn new(bytes: &'b [u8], stride: usize) -> Self {
        Self { bytes, stride }
    }

    /// Bytes from one row's start to the next's.
    pub(super) fn stride(&self) -> usize {
        self.stride
    }

    /// Rows held: none below `N` bytes a row.
    pub(super) fn count(&self) -> usize {
        if self.stride < N {
            return 0;
        }
        self.bytes.len().checked_div(self.stride).unwrap_or(0)
    }

    /// The first `N` bytes of row `i`; None past the last.
    pub(super) fn get(&self, i: usize) -> Option<&'b [u8; N]> {
        if i >= self.count() {
            return None;
        }
        let at = i.checked_mul(self.stride)?;
        self.bytes.get(at..)?.first_chunk::<N>()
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

    /// Every row's first `N` bytes, in order.
    pub(super) fn iter(self) -> impl Iterator<Item = &'b [u8; N]> + 'b {
        let rows = self.count();
        let (bytes, stride) = (self.bytes, self.stride.max(1));
        bytes
            .chunks_exact(stride)
            .take(rows)
            .filter_map(|r| r.first_chunk::<N>())
    }

    /// Rows at the start for which `pred` holds, `pred` holding for a prefix of the rows, by binary search.
    pub(super) fn partition_point(&self, pred: impl Fn(&[u8; N]) -> bool) -> usize {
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
    pub(super) fn find<K: Ord>(&self, want: &K, key: impl Fn(&[u8; N]) -> K) -> Option<usize> {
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

impl<const N: usize> Default for Rows<'_, N> {
    fn default() -> Self {
        Self::new(&[], N)
    }
}

#[cfg(test)]
mod tests {
    use super::Rows;

    #[test]
    fn longer_rows_read_by_their_first_bytes() {
        let bytes: Vec<u8> = (0..12).collect();
        let rows = Rows::<2>::new(&bytes, 3);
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
        let rows = Rows::<4>::new(&bytes, 3);
        assert_eq!(rows.count(), 0);
        assert_eq!(rows.get(0), None);
        assert_eq!(rows.iter().count(), 0);
    }
}
