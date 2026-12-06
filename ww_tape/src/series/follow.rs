//! A series track's grids followed through its index entries, the reader's side of the grid start marks
//! ([FLAG_GRID_START](crate::FLAG_GRID_START)): which chunk goes on from the grid of the chunk before it without its
//! head read.

use exact_units::Ratio64;

use crate::ItemNum;
use crate::index::IndexEntry;
use crate::series::SeriesGrid;

/// A series chunk of level 0 as its index entry tells it: what [GridFollow] judges it by, its head unread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntrySpan {
    /// Where its block starts in its piece; any offset that keeps the piece's file order will do.
    pub offset: u64,
    pub first_item: ItemNum,
    pub count: u64,
    pub first_tick: i64,
    pub last_tick: i64,
    /// The entry is marked a grid start ([IndexEntry::grid_start]).
    pub grid_start: bool,
}

impl From<&IndexEntry> for EntrySpan {
    fn from(e: &IndexEntry) -> Self {
        Self {
            offset: e.offset,
            first_item: e.first_item,
            count: e.count,
            first_tick: e.first_tick,
            last_tick: e.last_tick,
            grid_start: e.grid_start,
        }
    }
}

impl EntrySpan {
    /// The sample after its last.
    pub fn end_item(&self) -> ItemNum {
        self.first_item.saturating_add(self.count)
    }
}

/// The grid a reader follows through the series chunks of one track and tile in one piece, taken in sample order.
///
/// A chunk goes on from the grid of the newest chunk taken ([Self::goes_on]) when its entry is not marked a grid
/// start, its first sample is the one after that chunk's last, it comes after every chunk taken in the file, and its
/// first and last tick are its samples' on that grid. Any other chunk's head is read: the first of the piece, a marked
/// one, one after lost samples, one before a chunk taken in the file, one whose ticks don't fit. A writer marks every
/// change of grid or scale and every chunk out of sample order, so over a long recording the heads read are its
/// grids, not its chunks.
///
/// A mark left out may keep a chunk's first and last tick, so the ticks don't guard against it, and a chunk taken
/// this way has its head unread: a damaged head inside a grid is found by a read of the chunk, or by
/// [TapeReader::verify](crate::TapeReader::verify), not here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GridFollow {
    /// The grid of the newest chunk taken and where its samples end; None before the first and after a loss.
    newest: Option<(SeriesGrid, ItemNum)>,
    /// The offset of the chunk taken last in the file.
    last_offset: Option<u64>,
}

impl GridFollow {
    /// No chunk taken yet: the first chunk's head is read.
    pub const fn new() -> Self {
        Self {
            newest: None,
            last_offset: None,
        }
    }

    /// The grid and sample count of the chunk of `e` when it goes on from the newest chunk taken, for a series of
    /// `period` ticks per sample; None when its head must be read.
    pub fn goes_on(&self, period: Ratio64, e: &EntrySpan) -> Option<(SeriesGrid, u32)> {
        let (grid, end) = self.newest?;
        // a chunk before one already taken in the file was marked against the chunks before it in the file only
        let in_file_order = self.last_offset.is_none_or(|l| l <= e.offset);
        if e.grid_start || !in_file_order || end != e.first_item {
            return None;
        }
        let count = u32::try_from(e.count).ok()?;
        (grid.chunk_ticks(period, e.first_item, count) == Ok((e.first_tick, e.last_tick)))
            .then_some((grid, count))
    }

    /// The chunk of `e` taken on `grid`: the next chunk goes on from it.
    pub fn took(&mut self, grid: SeriesGrid, e: &EntrySpan) {
        self.newest = Some((grid, e.end_item()));
        self.last_offset = Some(self.last_offset.map_or(e.offset, |l| l.max(e.offset)));
    }

    /// The chunk after the newest taken was lost (its head didn't read, or a timeline refused it): the next chunk's
    /// head is read.
    pub fn lost(&mut self) {
        self.newest = None;
    }
}
