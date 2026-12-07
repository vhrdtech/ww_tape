//! The stretches of a series track in a final index ([StretchRow]): its samples' grids and scales without a chunk
//! head read.
//!
//! A final index states, for each series track it lists, the stretches of its chunks of level 0 in the block: each
//! run of samples on one grid at one scale, in sample order. Chunks on one grid at one scale whose samples touch or
//! overlap are one stretch; a gap, a change of scale or lost samples start the next. A reader takes each listed
//! chunk's grid from the stretch that holds its samples, checking the chunk's ticks against it, so a timeline of a
//! closed piece reads no chunk head ([TapeReader::series_timeline](crate::TapeReader::series_timeline)).
//!
//! They go on the track's list of series chunks of level 0 ([ListKey::SERIES](super::ListKey::SERIES)), which says
//! whether it states them (bit 0 of its flags); every other list states none, all of them. A writer that doesn't
//! know a chunk's grid (a damaged chunk a resume keeps), meets two grids or scales over the same samples, or a scale
//! longer than [STRETCH_SCALE_LEN_MAX] bytes, states none for the track: a reader reads its heads.

use crate::series::{SCALE_LEN_MAX, SeriesGrid, read_scale, scale_bytes};
use crate::{BlockKind, ItemNum, TrackId};

use super::{CRC, IndexBlock, IndexEntry, IndexError, Rows, TrackList, u32_len};

/// Bytes of one stretch row of a final index ([StretchRow]) this build writes, and the fewest it reads.
pub const STRETCH_LEN: usize = 64;
/// Longest scale a stretch row holds, in its shrink_wrap bytes: a power of 10 takes 2.
pub const STRETCH_SCALE_LEN_MAX: usize = 15;
/// Bit 0 of a list's flags in a final index's directory: it states the stretches of its series chunks of level 0.
pub(super) const TRACK_STRETCHES: u32 = 1;

/// Where a row's scale length is: its bytes follow.
const SCALE_AT: usize = 48;

const _: () = assert!(
    SCALE_AT + 1 + STRETCH_SCALE_LEN_MAX == STRETCH_LEN,
    "the scale fills the row"
);
const _: () = assert!(
    STRETCH_SCALE_LEN_MAX <= SCALE_LEN_MAX,
    "a row's scale is one a chunk head holds"
);

/// Samples `first_item..end_item` of a series track on one grid at one scale, as a final index states them: the
/// union of the samples of its chunks of level 0 there.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StretchRow {
    /// The first sample.
    pub first_item: ItemNum,
    /// One past the last sample.
    pub end_item: ItemNum,
    /// Tick of the first sample: the first tick of the chunk that starts the stretch.
    pub first_tick: i64,
    /// Tick of the last sample: the last tick of the chunk that ends it.
    pub last_tick: i64,
    /// The samples' grid and scale.
    pub grid: SeriesGrid,
}

impl StretchRow {
    /// The stretch of one chunk: its entry's samples and ticks, on `grid`.
    pub fn of_entry(e: &IndexEntry, grid: SeriesGrid) -> Self {
        Self {
            first_item: e.first_item,
            end_item: e.end_item(),
            first_tick: e.first_tick,
            last_tick: e.last_tick,
            grid,
        }
    }

    /// Whether the stretch holds samples `first..end`.
    pub fn holds(&self, first: ItemNum, end: ItemNum) -> bool {
        self.first_item <= first && end <= self.end_item
    }

    /// Take `next` into stretches `rows`, ascending, `next` starting at or after the last one's first sample: it
    /// joins the last when it is on its grid and scale and touches or overlaps it, else it follows it. False when it
    /// overlaps it on another grid or scale, or starts before it: the samples have no one grid.
    #[cfg(feature = "alloc")]
    pub fn merge(rows: &mut alloc::vec::Vec<Self>, next: Self) -> bool {
        match rows.last_mut() {
            Some(last) if next.first_item < last.first_item => false,
            Some(last) if last.grid == next.grid && next.first_item <= last.end_item => {
                if next.end_item > last.end_item {
                    last.end_item = next.end_item;
                    last.last_tick = next.last_tick;
                }
                true
            }
            Some(last) if next.first_item < last.end_item => false,
            _ => {
                rows.push(next);
                true
            }
        }
    }

    /// The row's bytes as a final index holds them; None for a scale longer than [STRETCH_SCALE_LEN_MAX] bytes.
    pub fn encode(&self) -> Option<[u8; STRETCH_LEN]> {
        let mut scale = [0u8; SCALE_LEN_MAX];
        let n = scale_bytes(&self.grid.scale, &mut scale).ok()?;
        let scale = scale
            .get(..n)
            .filter(|s| s.len() <= STRETCH_SCALE_LEN_MAX)?;
        let mut out = [0u8; STRETCH_LEN];
        let fields = self
            .first_item
            .get()
            .to_le_bytes()
            .into_iter()
            .chain(self.end_item.get().to_le_bytes())
            .chain(self.first_tick.to_le_bytes())
            .chain(self.last_tick.to_le_bytes())
            .chain(self.grid.grid_index.to_le_bytes())
            .chain(self.grid.grid_tick.to_le_bytes())
            .chain(u8::try_from(scale.len()).ok())
            .chain(scale.iter().copied());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        Some(out)
    }

    /// The row in `b`, checked: samples to hold, its grid at or before its first, a scale in exactly the bytes a
    /// writer writes for it, zero past its end ([IndexError::BadEntries] else).
    pub fn decode(b: &[u8; STRETCH_LEN]) -> Result<Self, IndexError> {
        let bad = IndexError::BadEntries;
        let (fixed, rest) = b.split_first_chunk::<SCALE_AT>().ok_or(bad)?;
        let (len, scale) = rest.split_first().ok_or(bad)?;
        let (scale, pad) = scale
            .split_at_checked(usize::from(*len))
            .filter(|_| usize::from(*len) <= STRETCH_SCALE_LEN_MAX)
            .ok_or(bad)?;
        if pad.iter().any(|b| *b != 0) {
            return Err(bad);
        }
        let scale = read_scale(scale).ok().ok_or(bad)?;
        let (words, _) = fixed.as_chunks::<8>();
        let [first, end, first_tick, last_tick, grid_index, grid_tick] = words else {
            return Err(bad);
        };
        let row = Self {
            first_item: ItemNum::new(u64::from_le_bytes(*first)),
            end_item: ItemNum::new(u64::from_le_bytes(*end)),
            first_tick: i64::from_le_bytes(*first_tick),
            last_tick: i64::from_le_bytes(*last_tick),
            grid: SeriesGrid {
                grid_index: u64::from_le_bytes(*grid_index),
                grid_tick: i64::from_le_bytes(*grid_tick),
                scale,
            },
        };
        if row.end_item <= row.first_item || row.grid.grid_index > row.first_item.get() {
            return Err(bad);
        }
        Ok(row)
    }
}

/// Whether `rows` are stretches as a writer writes them: ascending, apart, and no two neighbours on one grid and
/// scale touching ([StretchRow::merge] joins those).
pub(crate) fn rows_valid(rows: impl IntoIterator<Item = StretchRow>) -> bool {
    let mut prev: Option<StretchRow> = None;
    for r in rows {
        if prev.is_some_and(|p| {
            r.first_item < p.end_item || (r.first_item == p.end_item && r.grid == p.grid)
        }) {
            return false;
        }
        prev = Some(r);
    }
    true
}

/// The stretches a final index states for one series track ([write_index](super::write_index)): its chunks of level
/// 0 in the block, as [StretchRow::merge] joins them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrackStretches<'r> {
    pub track_id: TrackId,
    pub rows: &'r [StretchRow],
}

/// Stretch rows of `stretches`; saturating.
pub(super) fn stretch_count(stretches: &[TrackStretches<'_>]) -> usize {
    stretches
        .iter()
        .map(|t| t.rows.len())
        .fold(0, usize::saturating_add)
}

/// Whether `stretches` may go into a final index of `entries` (sorted by track id): ascending track ids, each a track
/// with a series chunk of level 0 among the entries; each track's rows as a writer writes them ([StretchRow::merge]), each with a scale a row holds,
/// reading back as itself, and holding the samples of each of its series chunks of level 0.
pub(super) fn stretches_fit(entries: &[IndexEntry], stretches: &[TrackStretches<'_>]) -> bool {
    let ascending = stretches
        .windows(2)
        .all(|w| matches!(w, [a, b] if a.track_id < b.track_id));
    ascending
        && stretches.iter().all(|t| {
            let track = || entries.iter().filter(|e| e.track_id == t.track_id);
            // the rows go on the track's list of series chunks of level 0
            let listed = track().any(is_stretched);
            // each row reads back as itself
            let rows_fit = rows_valid(t.rows.iter().copied())
                && t.rows.iter().all(|r| {
                    r.encode()
                        .and_then(|b| StretchRow::decode(&b).ok())
                        .is_some_and(|d| d == *r)
                });
            listed
                && rows_fit
                && track()
                    .filter(|e| is_stretched(e))
                    .all(|e| t.rows.iter().any(|r| r.holds(e.first_item, e.end_item())))
        })
}

/// Whether entry `e` is a series chunk of level 0: one a track's stretches hold.
pub(crate) fn is_stretched(e: &IndexEntry) -> bool {
    e.kind == BlockKind::Series && e.level == 0
}

impl<'b> IndexBlock<'b> {
    /// Stretch rows of the block, of every list.
    pub fn stretch_rows(&self) -> usize {
        self.stretch_rows
    }

    /// Where `list`'s stretch rows are in the block: offset and length in bytes. The range of a list of another block
    /// saturates past the block, and [Self::list_stretches] refuses it.
    pub fn stretches_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first_stretch)
                .saturating_mul(self.stretches.stride())
                .saturating_add(self.stretches_at),
            u32_len(list.stretches).saturating_mul(self.stretches.stride()),
        )
    }

    /// The stretch rows of `list` from their bytes ([Self::stretches_range]), checked against the list's stretches CRC
    /// and each other: each row reads, and they ascend apart as a writer writes them ([IndexError::BadEntries] else).
    /// None when the list states no stretches ([TrackList::stretches_known]).
    pub fn list_stretches<'e>(
        &self,
        list: &TrackList,
        bytes: &'e [u8],
    ) -> Result<Option<impl Iterator<Item = StretchRow> + 'e>, IndexError> {
        let first = crate::FromFile::new(list.first_stretch).within(self.stretch_rows)?;
        let n = crate::FromFile::new(list.stretches).within(self.stretch_rows)?;
        if first
            .checked_add(n)
            .is_none_or(|end| end > self.stretch_rows)
        {
            return Err(IndexError::BadEntries);
        }
        let (_, len) = self.stretches_range(list);
        if bytes.len() != len || CRC.checksum(bytes) != list.stretches_crc {
            return Err(IndexError::BadEntries);
        }
        stretch_rows(list, Rows::new(bytes, self.stretches.stride()))
    }

    /// The stretch rows of `list`, checked as [Self::list_stretches] checks them; None when the list states none, or
    /// for a list of another block. Rows that weren't read ([Self::read_head]) are refused.
    pub fn stretches(
        &self,
        list: &TrackList,
    ) -> Result<Option<impl Iterator<Item = StretchRow> + 'b>, IndexError> {
        let first = u32_len(list.first_stretch);
        let rows = first
            .checked_add(u32_len(list.stretches))
            .and_then(|end| self.stretches.slice(first, end))
            .ok_or(IndexError::BadEntries)?;
        stretch_rows(list, rows)
    }

    /// Whether `list`'s stretches, where it states them, hold the samples of each of its series chunks of level 0.
    pub(super) fn check_stretches(&self, list: &TrackList) -> Result<(), IndexError> {
        if self.stretches(list)?.is_none() {
            return Ok(());
        }
        let from = u32_len(list.first_stretch);
        let rows = self
            .stretches
            .slice(from, from.saturating_add(u32_len(list.stretches)))
            .unwrap_or_default();
        let first = u32_len(list.first);
        let held = (first..first.saturating_add(u32_len(list.count)))
            .map_while(|i| self.entry(i))
            .filter(is_stretched)
            .all(|e| {
                // the rows ascend: the one that may hold the chunk is the last starting at or before it
                let at = rows.partition_point(|r| {
                    r.first_chunk::<8>()
                        .is_some_and(|b| u64::from_le_bytes(*b) <= e.first_item.get())
                });
                at.checked_sub(1)
                    .and_then(|i| rows.get(i))
                    .and_then(|r| StretchRow::decode(r).ok())
                    .is_some_and(|r| r.holds(e.first_item, e.end_item()))
            });
        if held {
            Ok(())
        } else {
            Err(IndexError::BadEntries)
        }
    }
}

/// The stretches of `list` in `rows`, each read and all as a writer writes them ([IndexError::BadEntries] else); None
/// when the list states none.
fn stretch_rows<'e>(
    list: &TrackList,
    rows: Rows<'e, STRETCH_LEN>,
) -> Result<Option<impl Iterator<Item = StretchRow> + 'e>, IndexError> {
    if !list.stretches_known {
        return Ok(None);
    }
    if rows.iter().any(|r| StretchRow::decode(r).is_err())
        || !rows_valid(rows.iter().filter_map(|r| StretchRow::decode(r).ok()))
    {
        return Err(IndexError::BadEntries);
    }
    Ok(Some(rows.iter().filter_map(|r| StretchRow::decode(r).ok())))
}
