//! Pages of a final index's lists: one row per page ([PageRow]), and a page's entries read and checked alone.

use crate::{CRC, ItemNum, TrackId};

use super::{
    ENTRY_LEN, IndexBlock, IndexEntry, IndexError, ListKey, PAGE_LEN, Rows, TrackList,
    in_file_order, u32_len,
};

/// One page of a list in a final index: the CRC of its entries and what they cover, so a reader finds the
/// pages that hold a stretch of items or ticks without reading their entries.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageRow {
    /// CRC-32C of the page's entries' bytes.
    pub crc: u32,
    /// The smallest first item of its entries.
    pub first_item: ItemNum,
    /// The largest end item of its entries ([IndexEntry::end_item]).
    pub end_item: ItemNum,
    /// The smallest first tick of its entries.
    pub first_tick: i64,
    /// The largest last tick of its entries.
    pub last_tick: i64,
    /// The largest latest end of its entries: an events chunk's spans reach that far.
    pub latest_end: i64,
    /// The smallest low and the largest high of its entries' ranges ([IndexEntry::range]); None when none has one.
    pub range: Option<(u64, u64)>,
}

/// Bit 0 of a page row's flags: it holds a range.
const PAGE_RANGE: u32 = 1;

impl PageRow {
    /// The row of the entries in `bytes`, `entry_len` bytes each (at least [ENTRY_LEN], else none is read): their
    /// CRC, and their smallest and largest items, ticks and range values, each entry read alike whatever its kind.
    /// No entry gives the bounds a range can't have: first item [ItemNum::MAX], end item 0.
    pub fn of_entries(bytes: &[u8], entry_len: usize) -> Self {
        let mut row = Self {
            crc: CRC.checksum(bytes),
            first_item: ItemNum::MAX,
            end_item: ItemNum::ZERO,
            first_tick: i64::MAX,
            last_tick: i64::MIN,
            latest_end: i64::MIN,
            range: None,
        };
        if entry_len < ENTRY_LEN {
            return row;
        }
        let entries = bytes
            .chunks_exact(entry_len)
            .filter_map(|e| e.first_chunk::<ENTRY_LEN>())
            .map(IndexEntry::decode);
        for e in entries {
            row.first_item = row.first_item.min(e.first_item);
            row.end_item = row.end_item.max(e.end_item());
            row.first_tick = row.first_tick.min(e.first_tick);
            row.last_tick = row.last_tick.max(e.last_tick);
            row.latest_end = row.latest_end.max(e.latest_end);
            if let Some((lo, hi)) = e.range {
                row.range = Some(row.range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
            }
        }
        row
    }

    /// Whether an entry of the page may hold an item of `first..end`.
    pub fn holds_items(&self, first: ItemNum, end: ItemNum) -> bool {
        self.first_item < end && first < self.end_item
    }

    /// Whether an entry of the page may reach a tick of `first..=last`: its first tick at most `last`, and its last
    /// tick or latest end at least `first`.
    pub fn reaches_ticks(&self, first: i64, last: i64) -> bool {
        self.first_tick <= last && self.last_tick.max(self.latest_end) >= first
    }

    /// The row of `entries` as a final index writes them: pages of entries a reader holds read like a final index's.
    #[cfg(feature = "alloc")]
    pub(crate) fn of_held(entries: &[IndexEntry]) -> Self {
        let mut bytes = alloc::vec::Vec::with_capacity(entries.len().saturating_mul(ENTRY_LEN));
        for e in entries {
            bytes.extend_from_slice(&e.encode());
        }
        Self::of_entries(&bytes, ENTRY_LEN)
    }

    pub(super) fn decode(b: &[u8; PAGE_LEN]) -> Self {
        #[rustfmt::skip]
        let [
            c0, c1, c2, c3, f0, f1, f2, f3,
            i0, i1, i2, i3, i4, i5, i6, i7,
            e0, e1, e2, e3, e4, e5, e6, e7,
            t0, t1, t2, t3, t4, t5, t6, t7,
            s0, s1, s2, s3, s4, s5, s6, s7,
            l0, l1, l2, l3, l4, l5, l6, l7,
            a0, a1, a2, a3, a4, a5, a6, a7,
            z0, z1, z2, z3, z4, z5, z6, z7,
        ] = *b;
        let range = u32::from_le_bytes([f0, f1, f2, f3]) & PAGE_RANGE != 0;
        Self {
            crc: u32::from_le_bytes([c0, c1, c2, c3]),
            first_item: ItemNum::new(u64::from_le_bytes([i0, i1, i2, i3, i4, i5, i6, i7])),
            end_item: ItemNum::new(u64::from_le_bytes([e0, e1, e2, e3, e4, e5, e6, e7])),
            first_tick: i64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            last_tick: i64::from_le_bytes([s0, s1, s2, s3, s4, s5, s6, s7]),
            latest_end: i64::from_le_bytes([l0, l1, l2, l3, l4, l5, l6, l7]),
            range: range.then(|| {
                (
                    u64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7]),
                    u64::from_le_bytes([z0, z1, z2, z3, z4, z5, z6, z7]),
                )
            }),
        }
    }

    /// The row's bytes as a final index holds them.
    pub fn encode(&self) -> [u8; PAGE_LEN] {
        let mut out = [0u8; PAGE_LEN];
        let (lo, hi) = self.range.unwrap_or_default();
        let flags = if self.range.is_some() { PAGE_RANGE } else { 0 };
        let fields = self
            .crc
            .to_le_bytes()
            .into_iter()
            .chain(flags.to_le_bytes())
            .chain(self.first_item.get().to_le_bytes())
            .chain(self.end_item.get().to_le_bytes())
            .chain(self.first_tick.to_le_bytes())
            .chain(self.last_tick.to_le_bytes())
            .chain(self.latest_end.to_le_bytes())
            .chain(lo.to_le_bytes())
            .chain(hi.to_le_bytes());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        out
    }
}

/// Pages of a list of `count` entries, `page_entries` a page: none for 0 a page.
pub(super) fn pages_of(count: usize, page_entries: usize) -> usize {
    match page_entries {
        0 => 0,
        p => count.div_ceil(p),
    }
}

impl<'b> IndexBlock<'b> {
    /// Entries per page of a final index; 0 in a checkpoint, which has no pages.
    pub fn entries_per_page(&self) -> usize {
        self.page_entries
    }

    /// Pages of `list`: none for a list of no entries or a checkpoint.
    pub fn page_count(&self, list: &TrackList) -> usize {
        pages_of(u32_len(list.count), self.page_entries)
    }

    /// Where `list`'s page rows are in the block: offset and length in bytes. The range of a list of another block
    /// saturates past the block, and [Self::page_rows] refuses it.
    pub fn rows_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first_page)
                .saturating_mul(self.pages.stride())
                .saturating_add(self.rows_at),
            self.page_count(list).saturating_mul(self.pages.stride()),
        )
    }

    /// The page rows of `list` from their bytes ([Self::rows_range]), checked against the list's rows CRC
    /// ([IndexError::BadEntries] else), its first page first.
    pub fn page_rows<'e>(
        &self,
        list: &TrackList,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = PageRow> + 'e, IndexError> {
        let first = crate::FromFile::new(list.first_page).within(self.page_rows)?;
        if first
            .checked_add(self.page_count(list))
            .is_none_or(|end| end > self.page_rows)
        {
            return Err(IndexError::BadEntries);
        }
        let (_, n) = self.rows_range(list);
        if bytes.len() != n || CRC.checksum(bytes) != list.rows_crc {
            return Err(IndexError::BadEntries);
        }
        let rows = Rows::<PAGE_LEN>::new(bytes, self.pages.stride());
        Ok(rows.iter().map(PageRow::decode))
    }

    /// The page rows of `list`, its first page first; none for a list of another block, or when the rows weren't
    /// read ([Self::read_head]).
    pub fn pages(&self, list: &TrackList) -> impl Iterator<Item = PageRow> + 'b {
        let first = u32_len(list.first_page);
        let rows = first
            .checked_add(self.page_count(list))
            .and_then(|end| self.pages.slice(first, end))
            .unwrap_or_default();
        rows.iter().map(PageRow::decode)
    }

    /// Where page `page` of `list` is in the block: offset and length in bytes, and its entries; None past its last
    /// page.
    pub fn page_range(&self, list: &TrackList, page: usize) -> Option<(usize, usize, usize)> {
        let count = u32_len(list.count);
        let first = page.checked_mul(self.page_entries)?;
        let n = count.checked_sub(first)?.min(self.page_entries);
        if n == 0 {
            return None;
        }
        let (from, _) = self.list_range(list);
        let at = first.checked_mul(self.entry_len)?.checked_add(from)?;
        Some((at, n.checked_mul(self.entry_len)?, n))
    }

    /// The entries of page `page` of `list` from their bytes ([Self::page_range]), checked against the page's row: its
    /// CRC and every bound it states. Each entry is checked as [Self::read] checks it, of the list's track and key, in
    /// file order ([IndexError::BadEntries] else, and when the rows weren't read: [Self::read_head]).
    pub fn page_entries<'e>(
        &self,
        list: &TrackList,
        page: usize,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = IndexEntry> + 'e, IndexError> {
        let row = self.pages(list).nth(page).ok_or(IndexError::BadEntries)?;
        let (_, n, _) = self.page_range(list, page).ok_or(IndexError::BadEntries)?;
        if bytes.len() != n {
            return Err(IndexError::BadEntries);
        }
        page_entries(row, self.entry_len, bytes, list.order())
    }

    /// Whether the rows of `list`'s pages are those of its entries `bytes`, all of them.
    pub(super) fn check_pages(&self, list: &TrackList, bytes: &[u8]) -> Result<(), IndexError> {
        let page_len = self.page_entries.saturating_mul(self.entry_len);
        let mut rows = self.pages(list);
        if page_len > 0 {
            for page in bytes.chunks(page_len) {
                if rows.next() != Some(PageRow::of_entries(page, self.entry_len)) {
                    return Err(IndexError::BadEntries);
                }
            }
        }
        match rows.next() {
            None => Ok(()),
            Some(_) => Err(IndexError::BadEntries),
        }
    }
}

/// The entries of a page of list `of` (its track and key) in `bytes`, `entry_len` bytes each (as its index block
/// states, at least [ENTRY_LEN]), checked against `row`: its CRC and every bound it states. Each entry is checked as
/// [IndexBlock::read] checks it, of the list, in file order ([IndexError::BadEntries] else).
pub(crate) fn page_entries(
    row: PageRow,
    entry_len: usize,
    bytes: &[u8],
    of: (TrackId, ListKey),
) -> Result<impl Iterator<Item = IndexEntry> + '_, IndexError> {
    if entry_len < ENTRY_LEN
        || bytes.len().checked_rem(entry_len) != Some(0)
        || PageRow::of_entries(bytes, entry_len) != row
    {
        return Err(IndexError::BadEntries);
    }
    checked_entries(bytes, entry_len, of)
}

/// The entries in `bytes`, `entry_len` bytes each, each checked as [IndexBlock::read] checks it, of list `of` (its
/// track and key), in file order.
pub(super) fn checked_entries(
    bytes: &[u8],
    entry_len: usize,
    (track_id, key): (TrackId, ListKey),
) -> Result<impl Iterator<Item = IndexEntry> + '_, IndexError> {
    // an entry_len below ENTRY_LEN reads no entry: a head refuses it before
    let entry = |e: &[u8]| e.first_chunk::<ENTRY_LEN>().copied();
    let mut prev = None;
    for e in bytes.chunks_exact(entry_len.max(1)).filter_map(entry) {
        let e = IndexEntry::read(&e)?;
        if e.track_id != track_id
            || ListKey::of(&e) != key
            || !in_file_order(prev.iter().chain([&e]))
        {
            return Err(IndexError::BadEntries);
        }
        prev = Some(e);
    }
    Ok(bytes
        .chunks_exact(entry_len.max(1))
        .filter_map(entry)
        .map(|e| IndexEntry::decode(&e)))
}
