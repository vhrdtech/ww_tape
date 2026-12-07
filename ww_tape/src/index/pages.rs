//! Pages of a final index's lists: one row per page ([PageRow]), and a page's entries read and checked alone.

use crate::state::ItemHash;
use crate::{CRC, ItemNum, TrackId};
use exact_units::units::Item;
use exact_units::{Bytes, Count};
use zerocopy::little_endian::{I64, U32, U64};

use super::wire::{EntryLayout, PageLayout};
use super::{
    ENTRY_LEN, IndexBlock, IndexEntry, IndexError, ListKey, PAGE_LEN, Rows, STATE_TRACK_ID,
    TrackList, in_file_order, u32_len,
};

/// One page of a list in a final index: the CRC of its entries and what they cover.
///
/// A reader finds the pages that hold a stretch of items or ticks without reading their entries. The group facts a
/// reader keeping one chunk per first item takes of them ([KeptFacts]) let it count a list's chunks, items and bytes
/// from the rows. They are as the writer states them: [IndexBlock::page_entries] and verify check them.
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
    /// The page's entries taken alone, as [KeptFacts] takes them, its end item and last tick the row's; None when
    /// they don't come in order of first item, and the row doesn't state them.
    pub kept: Option<KeptFacts>,
    /// The track number of every entry of the page ([IndexEntry::number]); None when they differ.
    pub number: Option<u32>,
    /// Of a page of a state track's puts, those that are not a copy ([PagePuts]); None for any other page.
    pub puts: Option<PagePuts>,
}

/// A state track's put as the rule of copies compares it: its tick and its item's hash.
///
/// A put is a copy when its tick and item hash equal those of the put before it in its list, as a reader showing a
/// state track's puts drops a record equal to its slot's previous one. A keyed put's item holds its key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PutKey {
    /// The put's tick ([StateEntry::ticks](super::StateEntry::ticks)).
    pub ticks: i64,
    /// Its item's hash.
    pub hash: ItemHash,
}

impl PutKey {
    /// The put entry `e` lists; None unless it is a state track's put, in a list of [ListKey::state_track] past 0.
    pub fn of(e: &IndexEntry) -> Option<Self> {
        (e.track_id == STATE_TRACK_ID && ListKey::of(e).state_track != 0).then(|| Self {
            ticks: e.latest_end,
            hash: e.item_hash(),
        })
    }
}

/// The puts of a page of a state track's puts that are not a copy of the put before them ([PutKey]).
///
/// The put before a page's first is the last of the page before. Before a list's first page in an index block it is
/// the last put of the list in an index block before it in the piece, else the newest put of its state track in the
/// pieces before, as the writer knows it: a page read alone takes [Self::first_copy] as the row states it. Summed
/// over a list's pages, the counts give the puts a reader keeps without reading a page.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PagePuts {
    /// Puts of the page that are not a copy.
    pub fresh: u32,
    /// The page's first put is a copy of the put before it.
    pub first_copy: bool,
}

/// What a reader keeps of entries taken by first item, as a directory of chunks does.
///
/// Of one first item the first in chain order is kept; an entry of no items or starting inside one kept before is a
/// copy, passed over. An entry whose
/// ordinals or ticks can't be (first item plus items past u64, last tick before first), or a kept one starting
/// before the last tick of the one kept before it, ends what is kept: nothing after it is taken.
///
/// A page row states the facts of its entries taken alone ([PageRow::kept]); [Self::push_row] adds them to those
/// of the pages before, and [Self::of_rows] gives a list's from its rows, where the rows alone say them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct KeptFacts {
    /// Entries kept.
    pub kept: u64,
    /// Entries passed over: a copy of items kept before, or of no items.
    pub copies: u64,
    /// Items of the entries kept: the sum of their counts.
    pub items: Count<Item, u64>,
    /// Block bytes of the entries kept ([IndexEntry::len]), saturating.
    pub bytes: Bytes<u64>,
    /// The largest block of an entry kept; 0 for none.
    pub largest: Bytes<u32>,
    /// Entries kept whose first item is past the end of the one kept before it, or past 0 for the first.
    pub gaps: u64,
    /// The items of each entry kept when every one has as many and each starts where the one before ends; None
    /// otherwise and for none kept.
    pub step: Option<u64>,
    /// Past the last item kept; 0 for none.
    pub end_item: ItemNum,
    /// The last tick of the last entry kept; [i64::MIN] for none.
    pub last_tick: i64,
    /// No entry ended what is kept.
    pub sane: bool,
}

impl Default for KeptFacts {
    fn default() -> Self {
        Self::NONE
    }
}

/// Bit 0 of a page row's flags: it holds a range.
const PAGE_RANGE: u32 = 1;
/// Bit 1 of a page row's flags: its entries come in order of first item, and it states their group facts.
const PAGE_KEPT: u32 = 1 << 1;
/// Bit 2 of a page row's flags: no entry of its own ended what is kept ([KeptFacts::sane]).
const PAGE_SANE: u32 = 1 << 2;
/// Bit 3 of a page row's flags: its entries are of one track number, the one it states.
const PAGE_NUMBER: u32 = 1 << 3;
/// Bit 4 of a page row's flags: its entries are a state track's puts, and it states those that are not a copy.
const PAGE_PUTS: u32 = 1 << 4;
/// Bit 5 of a page row's flags: its first put is a copy of the put before it ([PagePuts::first_copy]).
const PAGE_FIRST_COPY: u32 = 1 << 5;

impl KeptFacts {
    /// Nothing taken yet.
    pub const NONE: Self = Self {
        kept: 0,
        copies: 0,
        items: Count::new(0),
        bytes: Bytes::new(0),
        largest: Bytes::new(0),
        gaps: 0,
        step: None,
        end_item: ItemNum::ZERO,
        last_tick: i64::MIN,
        sane: true,
    };

    /// Take entry `e`, after every entry taken so far, and before it in order of first item, of one first item
    /// earlier in chain order.
    pub fn push(&mut self, e: &IndexEntry) {
        if !self.sane {
            return;
        }
        if e.first_item.get().checked_add(e.count).is_none() || e.last_tick < e.first_tick {
            self.sane = false;
            return;
        }
        if e.count == 0 || e.first_item < self.end_item {
            self.copies = self.copies.saturating_add(1);
            return;
        }
        if self.kept > 0 && self.last_tick > e.first_tick {
            self.sane = false;
            return;
        }
        let gap = e.first_item > self.end_item;
        self.step = match self.step {
            _ if self.kept == 0 => Some(e.count),
            Some(s) if s == e.count && !gap => Some(s),
            _ => None,
        };
        self.gaps = self.gaps.saturating_add(u64::from(gap));
        self.kept = self.kept.saturating_add(1);
        // ordinals checked above: the items kept are apart, below u64::MAX together
        self.items = self.items.saturating_add(Count::new(e.count));
        self.bytes = self.bytes.saturating_add(Bytes::new(u64::from(e.len)));
        self.largest = self.largest.max(Bytes::new(e.len));
        self.end_item = e.end_item();
        self.last_tick = e.last_tick;
    }

    /// Take the entries of the page `row` names, after those taken so far, when its row alone says what they add:
    /// it states its group facts, kept every entry of its own, ended nothing, starts at or after the end of the
    /// items kept and at or after the last tick kept. Else nothing is taken and false is returned: a reader reads the
    /// page and takes its entries ([Self::push]).
    pub fn push_row(&mut self, row: &PageRow) -> bool {
        if !self.sane {
            // nothing after an end is taken, whatever the page holds
            return true;
        }
        let Some(page) = row.kept else { return false };
        // a copy or an end is decided by entries the row doesn't hold
        let whole = page.sane && page.copies == 0;
        if !whole {
            return false;
        }
        if page.kept == 0 {
            return true;
        }
        if row.first_item < self.end_item || (self.kept > 0 && self.last_tick > row.first_tick) {
            return false;
        }
        // with every entry kept, the row's bounds are those of the entries kept
        let gap = row.first_item > self.end_item;
        let lead = row.first_item > ItemNum::ZERO;
        self.step = match (self.step, page.step) {
            (_, s) if self.kept == 0 => s,
            (Some(a), Some(b)) if a == b && !gap => Some(a),
            _ => None,
        };
        self.gaps = self
            .gaps
            .saturating_add(page.gaps)
            .saturating_sub(u64::from(lead))
            .saturating_add(u64::from(gap));
        self.kept = self.kept.saturating_add(page.kept);
        self.items = self.items.saturating_add(page.items);
        self.bytes = self.bytes.saturating_add(page.bytes);
        self.largest = self.largest.max(page.largest);
        self.end_item = row.end_item;
        self.last_tick = row.last_tick;
        true
    }

    /// The facts of `entries`, in chain order, taken by first item.
    #[cfg(feature = "alloc")]
    pub fn of_entries(entries: &[IndexEntry]) -> Self {
        let mut sorted: alloc::vec::Vec<&IndexEntry> = entries.iter().collect();
        // stable: of one first item, chain order
        sorted.sort_by_key(|e| e.first_item);
        let mut k = Self::NONE;
        for e in sorted {
            k.push(e);
        }
        k
    }

    /// The facts of a list from its pages' rows `rows`, in chain order, without reading an entry; None when a row
    /// doesn't say them ([Self::push_row]).
    #[cfg(feature = "alloc")]
    pub fn of_rows(rows: &[PageRow]) -> Option<Self> {
        let mut sorted: alloc::vec::Vec<&PageRow> = rows.iter().collect();
        sorted.sort_by_key(|r| r.first_item);
        let mut k = Self::NONE;
        sorted.into_iter().all(|r| k.push_row(r)).then_some(k)
    }
}

impl PageRow {
    /// The row of the entries in `bytes`, `entry_len` bytes each (at least [ENTRY_LEN], else none is read): their
    /// CRC, and their smallest and largest items, ticks and range values, each entry read alike whatever its kind,
    /// and their group facts when they come in order of first item. No entry gives the bounds a range can't have:
    /// first item [ItemNum::MAX], end item 0. Of a page of a state track's puts it counts those that are not a copy,
    /// its first one a copy of nothing ([Self::of_entries_after]).
    pub fn of_entries(bytes: &[u8], entry_len: usize) -> Self {
        Self::of_entries_after(bytes, entry_len, None)
    }

    /// [Self::of_entries] of a page whose put before its first is `before` ([PagePuts]).
    pub fn of_entries_after(bytes: &[u8], entry_len: usize, before: Option<PutKey>) -> Self {
        let mut row = Self {
            crc: CRC.checksum(bytes),
            first_item: ItemNum::MAX,
            end_item: ItemNum::ZERO,
            first_tick: i64::MAX,
            last_tick: i64::MIN,
            latest_end: i64::MIN,
            range: None,
            kept: Some(KeptFacts::NONE),
            number: None,
            puts: None,
        };
        // an entry_len below ENTRY_LEN reads no entry
        let entries = Rows::<EntryLayout>::new(bytes, entry_len)
            .iter()
            .map(IndexEntry::of_layout);
        let (mut prev_first, mut numbers) = (ItemNum::ZERO, None);
        // the puts not a copy, and the put before the next; None after an entry of no put
        let mut puts = Some((
            PagePuts {
                fresh: 0,
                first_copy: false,
            },
            before,
        ));
        for (k, e) in entries.enumerate() {
            row.first_item = row.first_item.min(e.first_item);
            row.end_item = row.end_item.max(e.end_item());
            row.first_tick = row.first_tick.min(e.first_tick);
            row.last_tick = row.last_tick.max(e.last_tick);
            row.latest_end = row.latest_end.max(e.latest_end);
            if let Some((lo, hi)) = e.range {
                row.range = Some(row.range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
            }
            numbers = match numbers {
                None => Some(Some(e.number)),
                Some(n) => Some(n.filter(|n| *n == e.number)),
            };
            if e.first_item < prev_first {
                row.kept = None;
            }
            prev_first = e.first_item;
            if let Some(k) = &mut row.kept {
                k.push(&e);
            }
            puts = puts.and_then(|(mut p, prev)| {
                let put = PutKey::of(&e)?;
                if prev == Some(put) {
                    p.first_copy |= k == 0;
                } else {
                    // a page holds at most INDEX_PAGE_ENTRIES_MAX entries
                    p.fresh = p.fresh.saturating_add(1);
                }
                Some((p, Some(put)))
            });
        }
        // a page of no entry is no page of puts
        row.puts = puts.filter(|_| numbers.is_some()).map(|(p, _)| p);
        row.number = numbers.flatten();
        if let Some(k) = &mut row.kept {
            (k.end_item, k.last_tick) = (row.end_item, row.last_tick);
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

    /// The row of `entries`, after the put `before`, as a final index writes them: pages of entries a reader holds
    /// read like a final index's.
    #[cfg(feature = "alloc")]
    pub(crate) fn of_held(entries: &[IndexEntry], before: Option<PutKey>) -> Self {
        let mut bytes = alloc::vec::Vec::with_capacity(entries.len().saturating_mul(ENTRY_LEN));
        for e in entries {
            bytes.extend_from_slice(&e.encode());
        }
        Self::of_entries_after(&bytes, ENTRY_LEN, before)
    }

    /// The put before the first of the page `bytes`, `entry_len` bytes an entry, as this row states it: that first
    /// put itself when the row takes it as a copy, else none. A page read alone is checked with it.
    pub(crate) fn stated_before(&self, bytes: &[u8], entry_len: usize) -> Option<PutKey> {
        self.puts
            .filter(|p| p.first_copy)
            .and_then(|_| Rows::<EntryLayout>::new(bytes, entry_len).get(0))
            .and_then(|e| PutKey::of(&IndexEntry::of_layout(e)))
    }

    pub(super) fn of_layout(b: &PageLayout) -> Self {
        let flags = b.flags.get();
        let kept = (flags & PAGE_KEPT != 0).then(|| KeptFacts {
            kept: u64::from(b.kept.get()),
            copies: u64::from(b.copies.get()),
            gaps: u64::from(b.gaps.get()),
            largest: Bytes::new(b.largest.get()),
            items: Count::new(b.items.get()),
            bytes: Bytes::new(b.bytes.get()),
            step: Some(b.step.get()).filter(|s| *s > 0),
            end_item: ItemNum::new(b.end_item.get()),
            last_tick: b.last_tick.get(),
            sane: flags & PAGE_SANE != 0,
        });
        Self {
            crc: b.crc.get(),
            first_item: ItemNum::new(b.first_item.get()),
            end_item: ItemNum::new(b.end_item.get()),
            first_tick: b.first_tick.get(),
            last_tick: b.last_tick.get(),
            latest_end: b.latest_end.get(),
            range: (flags & PAGE_RANGE != 0).then(|| (b.range_low.get(), b.range_high.get())),
            kept,
            number: (flags & PAGE_NUMBER != 0).then(|| b.number.get()),
            puts: (flags & PAGE_PUTS != 0).then(|| PagePuts {
                fresh: b.puts.get(),
                first_copy: flags & PAGE_FIRST_COPY != 0,
            }),
        }
    }

    /// The row's bytes as a final index holds them.
    pub fn encode(&self) -> [u8; PAGE_LEN] {
        zerocopy::transmute!(self.layout())
    }

    pub(super) fn layout(&self) -> PageLayout {
        let (lo, hi) = self.range.unwrap_or_default();
        let k = self.kept.unwrap_or(KeptFacts {
            sane: false,
            ..KeptFacts::NONE
        });
        let flags = [
            (self.range.is_some(), PAGE_RANGE),
            (self.kept.is_some(), PAGE_KEPT),
            (self.kept.is_some() && k.sane, PAGE_SANE),
            (self.number.is_some(), PAGE_NUMBER),
            (self.puts.is_some(), PAGE_PUTS),
            (self.puts.is_some_and(|p| p.first_copy), PAGE_FIRST_COPY),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .fold(0, |f, (_, bit)| f | bit);
        // counts of one page, at most INDEX_PAGE_ENTRIES_MAX
        let small = |n: u64| U32::new(u32::try_from(n).unwrap_or(u32::MAX));
        PageLayout {
            crc: U32::new(self.crc),
            flags: U32::new(flags),
            first_item: U64::new(self.first_item.get()),
            end_item: U64::new(self.end_item.get()),
            first_tick: I64::new(self.first_tick),
            last_tick: I64::new(self.last_tick),
            latest_end: I64::new(self.latest_end),
            range_low: U64::new(lo),
            range_high: U64::new(hi),
            kept: small(k.kept),
            copies: small(k.copies),
            gaps: small(k.gaps),
            largest: U32::new(k.largest.get()),
            items: U64::new(k.items.get()),
            bytes: U64::new(k.bytes.get()),
            step: U64::new(k.step.unwrap_or(0)),
            number: U32::new(self.number.unwrap_or(0)),
            puts: U32::new(self.puts.map_or(0, |p| p.fresh)),
        }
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
        let rows = Rows::<PageLayout>::new(bytes, self.pages.stride());
        Ok(rows.iter().map(PageRow::of_layout))
    }

    /// The page rows of `list`, its first page first; none for a list of another block, or when the rows weren't
    /// read ([Self::read_head]).
    pub fn pages(&self, list: &TrackList) -> impl Iterator<Item = PageRow> + 'b {
        let first = u32_len(list.first_page);
        let rows = first
            .checked_add(self.page_count(list))
            .and_then(|end| self.pages.slice(first, end))
            .unwrap_or_default();
        rows.iter().map(PageRow::of_layout)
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

    /// Whether the rows of `list`'s pages are those of its entries `bytes`, all of them: each page's puts after the
    /// last of the page before, the first page's as its row states them ([PagePuts]).
    pub(super) fn check_pages(&self, list: &TrackList, bytes: &[u8]) -> Result<(), IndexError> {
        let page_len = self.page_entries.saturating_mul(self.entry_len);
        let mut rows = self.pages(list);
        if page_len > 0 {
            let mut before = None;
            for (k, page) in bytes.chunks(page_len).enumerate() {
                let row = rows.next().ok_or(IndexError::BadEntries)?;
                if k == 0 {
                    before = row.stated_before(page, self.entry_len);
                }
                if row != PageRow::of_entries_after(page, self.entry_len, before) {
                    return Err(IndexError::BadEntries);
                }
                before = last_put(page, self.entry_len);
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
        || PageRow::of_entries_after(bytes, entry_len, row.stated_before(bytes, entry_len)) != row
    {
        return Err(IndexError::BadEntries);
    }
    checked_entries(bytes, entry_len, of)
}

/// The put the last entry in `bytes`, `entry_len` bytes each, lists; None when it lists none.
pub(super) fn last_put(bytes: &[u8], entry_len: usize) -> Option<PutKey> {
    let rows = Rows::<EntryLayout>::new(bytes, entry_len);
    let last = rows.count().checked_sub(1)?;
    PutKey::of(&IndexEntry::of_layout(rows.get(last)?))
}

/// The entries in `bytes`, `entry_len` bytes each, each checked as [IndexBlock::read] checks it, of list `of` (its
/// track and key), in file order.
pub(super) fn checked_entries(
    bytes: &[u8],
    entry_len: usize,
    (track_id, key): (TrackId, ListKey),
) -> Result<impl Iterator<Item = IndexEntry> + '_, IndexError> {
    // an entry_len below ENTRY_LEN reads no entry: a head refuses it before
    let entries = Rows::<EntryLayout>::new(bytes, entry_len);
    let mut prev = None;
    for e in entries.iter() {
        let e = IndexEntry::read_layout(e)?;
        if e.track_id != track_id
            || ListKey::of(&e) != key
            || !in_file_order(prev.iter().chain([&e]))
        {
            return Err(IndexError::BadEntries);
        }
        prev = Some(e);
    }
    Ok(entries.iter().map(IndexEntry::of_layout))
}
