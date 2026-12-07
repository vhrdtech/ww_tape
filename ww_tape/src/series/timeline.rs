//! [SeriesTimeline]: the grids of a series' chunks in order, checked between neighbours, and the tick and scale of
//! any sample.

use alloc::vec::Vec;

use exact_units::{Magnitude, Ratio64};

use super::{SeriesError, SeriesGrid, is_gap};
use crate::ChunkHead;
use crate::ItemNum;

/// Samples `first_item..end_item` of a series on one grid at one scale: one chunk, or consecutive chunks merged.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SeriesStretch {
    /// The first sample.
    pub first_item: ItemNum,
    /// One past the last sample.
    pub end_item: ItemNum,
    /// The samples' grid and scale.
    pub grid: SeriesGrid,
}

impl SeriesStretch {
    /// Index of the last sample: `end_item` is above `first_item` in a stretch of a timeline.
    fn last_item(&self) -> ItemNum {
        self.end_item.saturating_sub(1)
    }
}

/// The grids of one series track, from its chunk heads in any order, checked as they come.
///
/// Each chunk is checked against its own grid ([SeriesGrid::of_chunk]) and against the chunks next to it in sample
/// order: no sample held twice on two grids or at two scales, and a chunk on a new grid (a gap) after the last tick
/// of the one before and before the first tick of the one after. A damaged or forged head is refused and the
/// stretches kept stay consistent. A chunk seen again (a piece read twice) is taken once. Chunks on one grid at one
/// scale whose samples touch or overlap are kept as one [SeriesStretch], as a final index's stretch rows join them, so
/// a timeline holds one entry per gap or change of scale, plus one per run of lost chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesTimeline {
    period: Ratio64,
    stretches: Vec<SeriesStretch>,
}

impl SeriesTimeline {
    /// No chunks yet, for a series of `period` ticks per sample.
    pub fn new(period: Ratio64) -> Self {
        Self {
            period,
            stretches: Vec::new(),
        }
    }

    pub fn period(&self) -> Ratio64 {
        self.period
    }

    /// The stretches, in order of first sample, none overlapping.
    pub fn stretches(&self) -> &[SeriesStretch] {
        &self.stretches
    }

    /// Add the chunk `head`: its grid checked against its ticks, then against the stretches before and after it. A
    /// push before the last stretch moves the stretches after it: for many heads out of order, use [Self::from_chunks].
    pub fn push_chunk(&mut self, head: &ChunkHead) -> Result<(), SeriesError> {
        let grid = SeriesGrid::of_chunk(head, self.period)?;
        self.push(head.first_item, head.count, grid)
    }

    /// Add `count` samples from `first_item` on `grid`, checked against the stretches before and after them: what
    /// a writer that holds no chunk head yet (a summary builder) adds. Samples held already on the same grid at the
    /// same scale join their stretch, as chunks that touch or overlap make one stretch row of a final index.
    pub fn push(
        &mut self,
        first_item: ItemNum,
        count: u32,
        grid: SeriesGrid,
    ) -> Result<(), SeriesError> {
        grid.chunk_ticks(self.period, first_item, count)?;
        let end_item = first_item
            .checked_add(u64::from(count))
            .ok_or(SeriesError::NoSamples { first_item })?;
        // the stretches ascend and don't overlap: `at..to` are those holding some of the new samples
        let at = self.stretches.partition_point(|s| s.end_item <= first_item);
        let to = self.stretches.get(at..).map_or(at, |rest| {
            at.saturating_add(rest.partition_point(|s| s.first_item < end_item))
        });
        let held = self.stretches.get(at..to).unwrap_or_default();
        // samples held already on the same grid at the same scale hold the same ticks: they join, as in a stretch row
        if held.iter().any(|s| s.grid != grid) {
            return Err(SeriesError::Overlap { first_item });
        }
        let union = SeriesStretch {
            first_item: held
                .first()
                .map_or(first_item, |s| s.first_item.min(first_item)),
            end_item: held.last().map_or(end_item, |s| s.end_item.max(end_item)),
            grid,
        };
        if let [s] = held
            && *s == union
        {
            // a repeat: every sample inside one stretch
            return Ok(());
        }
        let union_first_tick = self.tick_on(&union, union.first_item)?;
        let union_last_tick = self.tick_on(&union, union.last_item())?;
        let before = at.checked_sub(1).and_then(|i| self.stretches.get(i));
        if let Some(b) = before
            && !b.grid.same_grid(&grid)
        {
            let last = self.tick_on(b, b.last_item())?;
            if !is_gap(self.period, last, union_first_tick) {
                return Err(SeriesError::GridTooClose { first_item });
            }
        }
        let after = self.stretches.get(to);
        if let Some(a) = after
            && !a.grid.same_grid(&grid)
        {
            let first = self.tick_on(a, a.first_item)?;
            if !is_gap(self.period, union_last_tick, first) {
                return Err(SeriesError::GridTooClose { first_item });
            }
        }
        let mut new = union;
        let mut from = at;
        let mut end = to;
        if let Some(b) = before.filter(|b| b.grid == grid && b.end_item == union.first_item) {
            new.first_item = b.first_item;
            from = at.saturating_sub(1);
        }
        if let Some(a) = after.filter(|a| a.grid == grid && a.first_item == union.end_item) {
            new.end_item = a.end_item;
            end = to.saturating_add(1);
        }
        self.stretches.splice(from..end, [new]);
        Ok(())
    }

    /// The timeline of a track's chunk heads in any order. They are sorted by first sample (stably) and pushed in
    /// that order, so the result doesn't depend on the order given and each push appends or merges: n log n. A head
    /// that fails a check is left out and its error returned beside the timeline, so one damaged head costs only its
    /// chunk.
    pub fn from_chunks<'h>(
        period: Ratio64,
        heads: impl IntoIterator<Item = &'h ChunkHead>,
    ) -> (Self, Vec<SeriesError>) {
        let mut heads: Vec<&ChunkHead> = heads.into_iter().collect();
        heads.sort_by_key(|h| h.first_item);
        let mut t = Self::new(period);
        let mut errors = Vec::new();
        for h in heads {
            if let Err(e) = t.push_chunk(h) {
                errors.push(e);
            }
        }
        (t, errors)
    }

    /// The stretch holding sample `index`; None when no chunk seen holds it.
    pub fn stretch_of(&self, index: ItemNum) -> Option<&SeriesStretch> {
        let at = self.stretches.partition_point(|s| s.end_item <= index);
        self.stretches.get(at).filter(|s| s.first_item <= index)
    }

    /// The grid sample `index` is on: its stretch's, or for a sample no chunk seen holds, the grid of the stretch
    /// before when the stretch after is on the same grid (a lost chunk). None before the first stretch, in a gap,
    /// or past the last.
    pub fn grid_of(&self, index: ItemNum) -> Option<&SeriesGrid> {
        let at = self.stretches.partition_point(|s| s.end_item <= index);
        let after = self.stretches.get(at)?;
        if after.first_item <= index {
            return Some(&after.grid);
        }
        let before = self.stretches.get(at.checked_sub(1)?)?;
        before.grid.same_grid(&after.grid).then_some(&before.grid)
    }

    /// Tick of sample `index`, rounded down: on its stretch's grid, or on the grid around it when it is a lost
    /// sample ([Self::grid_of]); None where no grid holds it or past i64.
    pub fn tick(&self, index: ItemNum) -> Option<i64> {
        self.grid_of(index)?.tick(self.period, index)
    }

    /// The scale of sample `index`'s stored numbers; None when no chunk seen holds it.
    pub fn scale(&self, index: ItemNum) -> Option<Magnitude> {
        self.stretch_of(index).map(|s| s.grid.scale)
    }

    /// Whether a gap comes before stretch `i`: the stretch before is on another grid.
    pub fn gap_before(&self, i: usize) -> bool {
        match (
            i.checked_sub(1).and_then(|p| self.stretches.get(p)),
            self.stretches.get(i),
        ) {
            (Some(b), Some(s)) => !b.grid.same_grid(&s.grid),
            _ => false,
        }
    }

    /// Tick of sample `index` of stretch `s`.
    fn tick_on(&self, s: &SeriesStretch, index: ItemNum) -> Result<i64, SeriesError> {
        s.grid
            .tick(self.period, index)
            .ok_or(SeriesError::TickOverflow { index })
    }
}
