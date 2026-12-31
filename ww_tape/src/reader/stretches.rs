//! The stretches of a series track in a closed piece: the stretch rows of its final index ([StretchRow]), read
//! without an entry or a chunk head.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::{ByteSource, R, ReadError, TapeReader, in_piece, wide};
use crate::index::{
    IndexBlock, IndexEntry, IndexError, ListKey, StretchRow, TrackList, is_stretched,
};
use crate::series::{SeriesGrid, SeriesTimeline};
use crate::{BlockKind, ChunkHead, ItemNum, MAX_BLOCK_LEN, Ratio64, TrackId};

/// Most stretch rows of a final index [TapeReader::verify](super::TapeReader::verify) takes, and most runs of samples
/// of their tracks' chunks it holds apart: a piece stating more doesn't verify.
///
/// Verify holds each stretch a final index states, and the samples its tracks' chunks cover so far; a writer's
/// stretches are its grids, gaps and changes of scale, so this bounds what it holds where a piece of hostile bytes
/// states a stretch per chunk.
pub const VERIFY_STRETCHES_MAX: usize = 1 << 20;

impl<S: ByteSource> TapeReader<S> {
    /// The stretches of series track `track_id` in piece `i`: its runs of samples on one grid at one scale, in
    /// sample order, as the final index blocks of the piece state them ([StretchRow]), joined over the blocks. A
    /// closed piece reads only the heads of its final index blocks and the track's stretch rows in each.
    ///
    /// None where the piece doesn't state them: a piece whose entries a scan or its checkpoints gave, one with a
    /// final index block a lookup found damaged ([Self::index_loss]), a block whose
    /// list of the track states none ([TrackList::stretches_known](crate::index::TrackList::stretches_known)), or
    /// blocks giving the same samples two grids. A track no block lists has none.
    pub fn series_stretches(&self, i: usize, track_id: TrackId) -> R<Option<Vec<StretchRow>>, S> {
        let p = self.piece(i)?;
        if p.held().is_some() {
            return Ok(None);
        }
        let blocks = self.final_heads(p, |off, ix| {
            // a block of no series chunk of level 0 of the track states its stretches: none
            let Some(list) = ix.list(track_id, ListKey::SERIES) else {
                return Ok(Some(Vec::new()));
            };
            let (from, n) = ix.stretches_range(&list);
            if n > MAX_BLOCK_LEN {
                return Err(ReadError::Index(IndexError::BadHead));
            }
            let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
            let rows = ix.list_stretches(&list, &bytes).map_err(ReadError::Index)?;
            Ok(rows.map(Iterator::collect::<Vec<_>>))
        })?;
        let mut all = Vec::new();
        for rows in blocks {
            let Some(rows) = rows else {
                return Ok(None);
            };
            all.extend(rows);
        }
        all.sort_by_key(|r| r.first_item);
        let mut joined = Vec::with_capacity(all.len());
        for r in all {
            if !StretchRow::merge(&mut joined, r) {
                return Ok(None);
            }
        }
        Ok(Some(joined))
    }

    /// The stretches a timeline of series track `track_id` in piece `i` takes each chunk's grid from: none where the
    /// piece states none, or where its final index doesn't read and the heads say the grids.
    pub(super) fn timeline_stretches(&self, i: usize, track_id: TrackId) -> R<Vec<StretchRow>, S> {
        match self.series_stretches(i, track_id) {
            Ok(rows) => Ok(rows.unwrap_or_default()),
            Err(ReadError::Index(_)) => Ok(Vec::new()),
            Err(other) => Err(other),
        }
    }
}

/// The timeline of `stretches` (ascending) of `period` ticks per sample: one push per row, with no entry or head.
/// None where there are none, or a row doesn't fit: more samples than a chunk holds, ticks other than its grid's, or
/// a row the timeline refuses. The entries and heads say then.
pub(super) fn timeline_of(stretches: &[StretchRow], period: Ratio64) -> Option<SeriesTimeline> {
    if stretches.is_empty() {
        return None;
    }
    let mut timeline = SeriesTimeline::new(period);
    for r in stretches {
        let count = u32::try_from(r.end_item.get().checked_sub(r.first_item.get())?).ok()?;
        let ticks = r.grid.chunk_ticks(period, r.first_item, count).ok()?;
        if ticks != (r.first_tick, r.last_tick) {
            return None;
        }
        timeline.push(r.first_item, count, r.grid).ok()?;
    }
    Some(timeline)
}

/// The grid of the chunk of entry `e` and its samples, of `period` ticks each, from the stretch of `stretches`
/// (ascending) that holds them, when the entry's first and last ticks lie on it; None else.
pub(super) fn listed_grid(
    stretches: &[StretchRow],
    e: &IndexEntry,
    period: Ratio64,
) -> Option<(SeriesGrid, u32)> {
    // the rows ascend apart: the one that may hold the chunk is the last starting at or before it
    let at = stretches.partition_point(|r| r.first_item <= e.first_item);
    let row = stretches.get(at.checked_sub(1)?)?;
    let count = u32::try_from(e.count).ok()?;
    let fits = row.holds(e.first_item, e.end_item())
        && row.grid.chunk_ticks(period, e.first_item, count) == Ok((e.first_tick, e.last_tick));
    fits.then_some((row.grid, count))
}

/// What [TapeReader::verify](super::TapeReader::verify) checks of the stretches a final index states: each listed
/// series chunk of level 0 of a track whose stretches are stated lies in one, on its grid and scale, the stretch's
/// first and last tick the first and last of the chunks at its ends, and the chunks cover each stretch whole. A track
/// a block states no stretches of costs a reader its heads only, and is not checked.
pub(super) struct StretchCheck {
    /// Each track's stretches, joined over the final index blocks; None where a block states none
    tracks: BTreeMap<TrackId, Option<Vec<StretchRow>>>,
    /// The samples the chunks walked of each track whose stretches are stated cover: each run's first and end
    covered: BTreeMap<(TrackId, u64), u64>,
    /// Stretch rows held
    rows: usize,
    /// Everything taken so far holds
    holds: bool,
}

impl StretchCheck {
    /// A check of no stretches yet.
    pub(super) fn new() -> Self {
        Self {
            tracks: BTreeMap::new(),
            covered: BTreeMap::new(),
            rows: 0,
            holds: true,
        }
    }

    /// Take the stretches list `list` of final index block `ix`, read whole, states.
    pub(super) fn list(&mut self, ix: &IndexBlock<'_>, list: &TrackList) {
        // only a list of series chunks of level 0 states stretches; another states none, all of them
        if !list.key.is_stretched() {
            return;
        }
        let rows = match ix.stretches(list) {
            Ok(Some(rows)) => rows,
            Ok(None) => {
                self.tracks.insert(list.track_id, None);
                return;
            }
            Err(_) => {
                self.holds = false;
                return;
            }
        };
        if let Some(held) = self
            .tracks
            .entry(list.track_id)
            .or_insert_with(|| Some(Vec::new()))
        {
            for r in rows {
                self.rows = self.rows.saturating_add(1);
                if self.rows > VERIFY_STRETCHES_MAX {
                    self.holds = false;
                    return;
                }
                held.push(r);
            }
        }
    }

    /// Join each track's stretches over the blocks, as [TapeReader::series_stretches] does: a track whose blocks give
    /// the same samples two grids states none.
    pub(super) fn joined(&mut self) {
        for rows in self.tracks.values_mut() {
            if let Some(all) = rows.take() {
                let mut all = all;
                all.sort_by_key(|r| r.first_item);
                let mut joined = Vec::with_capacity(all.len());
                let fits = all.into_iter().all(|r| StretchRow::merge(&mut joined, r));
                *rows = fits.then_some(joined);
            }
        }
    }

    /// The stretches stated of track `track_id`; None where they aren't.
    fn of(&self, track_id: TrackId) -> Option<&[StretchRow]> {
        self.tracks.get(&track_id).and_then(Option::as_deref)
    }

    /// The listed chunk of head `head`, walked: a series chunk of level 0 of a track whose stretches are stated lies in
    /// one, on its grid, and covers its samples.
    pub(super) fn chunk(&mut self, head: &ChunkHead) {
        if head.kind != BlockKind::Series || head.level != 0 {
            return;
        }
        let Some(rows) = self.of(head.track_id) else {
            return;
        };
        let end = head.first_item.saturating_add(u64::from(head.count));
        let at = rows.partition_point(|r| r.first_item <= head.first_item);
        let fits = at
            .checked_sub(1)
            .and_then(|i| rows.get(i))
            .is_some_and(|r| {
                head.grid == Some(r.grid)
                    && r.holds(head.first_item, end)
                    && (r.first_item != head.first_item || r.first_tick == head.first_tick)
                    && (r.end_item != end || r.last_tick == head.last_tick)
            });
        self.holds &= fits;
        self.cover(head.track_id, head.first_item, end);
    }

    /// The entry `e` of a damaged block kept: a series chunk of level 0 of a track whose stretches are stated has no
    /// grid to check, which its writer would have known.
    pub(super) fn damaged(&mut self, e: &IndexEntry) {
        if is_stretched(e) && self.of(e.track_id).is_some() {
            self.holds = false;
        }
    }

    /// Samples `first..end` of track `track_id` covered, joined with the runs they touch.
    fn cover(&mut self, track_id: TrackId, first: ItemNum, end: ItemNum) {
        let (mut from, mut to) = (first.get(), end.get());
        let before = self.covered.range(..=(track_id, from)).next_back();
        if let Some((&(t, start), &stop)) = before
            && t == track_id
            && stop >= from
        {
            from = start;
            to = to.max(stop);
        }
        let touched: Vec<_> = self
            .covered
            .range((track_id, from)..=(track_id, to))
            .map(|(k, stop)| (*k, *stop))
            .collect();
        for (k, stop) in touched {
            to = to.max(stop);
            self.covered.remove(&k);
        }
        self.covered.insert((track_id, from), to);
        if self.covered.len() > VERIFY_STRETCHES_MAX {
            self.holds = false;
        }
    }

    /// Stretch rows and runs of samples held.
    pub(super) fn held(&self) -> usize {
        self.rows.saturating_add(self.covered.len())
    }

    /// Whether everything taken holds and the chunks walked cover each stretch stated whole.
    pub(super) fn holds(&self) -> bool {
        self.holds
            && self.tracks.iter().all(|(track_id, rows)| {
                rows.iter().flatten().all(|r| {
                    let run = self
                        .covered
                        .range(..=(*track_id, r.first_item.get()))
                        .next_back();
                    run.is_some_and(|(&(t, _), &stop)| t == *track_id && stop >= r.end_item.get())
                })
            })
    }
}
