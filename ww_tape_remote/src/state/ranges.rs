//! The exact ranges of a file: those asked for, those here ([Pieces]) and the requests that bring many at once.
//!
//! A range is asked for by views alone. The wants of a file never overlap: what an ask names again belongs to both views.

use core::ops::Range;
use std::collections::BTreeSet;
use std::sync::Arc;

use super::{FileNo, Job, State};
use crate::blocks::{BLOCK, Part, of_range, start_of, wide};
use crate::cache::ranges::Kept;
use crate::pieces::{Held, Piece};
use crate::serve::ANSWER;
use crate::transport::TransportError;

/// The most bytes of exact ranges held in memory because the cache doesn't keep them, 32 MiB.
pub const HELD_RANGES_LEN_MAX: u64 = 32 << 20;

/// Ranges with no more than this between them are fetched as one: about what one more range costs in a request, its answer
/// and the cache's records.
const JOINED_WITHIN: u64 = 128;

/// A range asked for.
pub(super) struct RangeWant {
    end: u64,
    /// The views that asked and still want it.
    views: BTreeSet<u64>,
    /// The number of the newest ask.
    asked: u64,
    /// A request for it is under way.
    taken: bool,
}

/// A range that a request brought, and the number of its record when the cache keeps it.
pub(crate) struct Came {
    pub(crate) start: u64,
    pub(crate) bytes: Vec<u8>,
    pub(crate) record: Option<u64>,
}

/// Whether ranges `a` and `b`, `a` before `b`, go into one when each request takes `max` ranges.
///
/// A request of one range joins those that lie in one block or in neighbouring ones: as whole blocks they were one request,
/// so there are no more requests than that way, and no more bytes.
fn are_joined(a: &Range<u64>, b: &Range<u64>, max: usize) -> bool {
    let gap = b.start.saturating_sub(a.end);
    let last = a.end.saturating_sub(1) / BLOCK;
    gap <= JOINED_WITHIN || (max == 1 && b.start / BLOCK <= last.saturating_add(1))
}

impl State {
    /// Ask for exactly the bytes of `missing`, which the caller just looked for, for `view`. What is on its way already is
    /// not asked for twice, and comes for this view too. True when any is listed as here: it came since the look, and
    /// nothing is asked for it.
    pub(crate) fn ask_ranges(
        &mut self,
        no: FileNo,
        missing: &[Part],
        view: u64,
        piece_max: u64,
    ) -> Result<bool, TransportError> {
        let lacking = self.lacking(no, missing);
        let some_came = lacking.len() < missing.len();
        if lacking.is_empty() {
            return Ok(some_came);
        }
        if let Some(error) = self.files.get(&no).and_then(|f| f.stopped.as_ref()) {
            return Err(error.clone());
        }
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for bytes in lacking.into_iter().map(Part::bytes) {
            match ranges.last_mut() {
                Some(last) if last.end == bytes.start => last.end = bytes.end,
                _ => ranges.push(bytes),
            }
        }
        let asked = self.number();
        for range in ranges {
            let lacks = match self.files.get(&no) {
                Some(file) => file.pieces.gaps(range),
                None => return Ok(some_came),
            };
            for gap in lacks {
                for gap in self.not_in_blocks(no, gap, view, asked) {
                    self.want_range(no, gap, view, asked, piece_max.max(1));
                }
            }
        }
        Ok(some_came)
    }

    /// The parts of `range` in no block that is asked for; those blocks are now wanted by `view` too.
    fn not_in_blocks(
        &mut self,
        no: FileNo,
        range: Range<u64>,
        view: u64,
        asked: u64,
    ) -> Vec<Range<u64>> {
        let mut out: Vec<Range<u64>> = Vec::new();
        for block in of_range(&range) {
            let start = range.start.max(start_of(block));
            let end = range.end.min(start_of(block.saturating_add(1)));
            let need = end.saturating_sub(start_of(block));
            if let Some(want) = self.wants.get_mut(&(no, block))
                && want.need >= need
            {
                want.views.insert(view);
                want.asked = asked;
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => out.push(start..end),
            }
        }
        out
    }

    fn want_range(&mut self, no: FileNo, range: Range<u64>, view: u64, asked: u64, max: u64) {
        let mut at = range.start;
        while at < range.end {
            let before = self.range_wants.range(..=(no, at)).next_back();
            let before = before.filter(|((of, _), w)| *of == no && w.end > at);
            if let Some(key) = before.map(|(key, _)| *key) {
                if let Some(want) = self.range_wants.get_mut(&key) {
                    want.views.insert(view);
                    want.asked = asked;
                    at = want.end;
                }
                continue;
            }
            let next = self.range_wants.range((no, at)..(no, range.end)).next();
            let end = next.map_or(range.end, |((_, start), _)| *start);
            let end = end.min(at.saturating_add(max));
            self.range_wants.insert(
                (no, at),
                RangeWant {
                    end,
                    views: BTreeSet::from([view]),
                    asked,
                    taken: false,
                },
            );
            at = end;
        }
    }

    /// Whether each byte of `range` is in a piece or on its way as an exact range, some of them the latter. When `view` is
    /// given, those come for it too.
    pub(crate) fn is_coming(&mut self, no: FileNo, range: Range<u64>, view: Option<u64>) -> bool {
        let Some(file) = self.files.get(&no) else {
            return false;
        };
        let mut keys = Vec::new();
        for gap in file.pieces.gaps(range) {
            let mut at = gap.start;
            while at < gap.end {
                let before = self.range_wants.range(..=(no, at)).next_back();
                let Some((key, want)) = before.filter(|((of, _), w)| *of == no && w.end > at)
                else {
                    return false;
                };
                keys.push(*key);
                at = want.end;
            }
        }
        if let Some(view) = view {
            for key in &keys {
                if let Some(want) = self.range_wants.get_mut(key) {
                    want.views.insert(view);
                }
            }
        }
        !keys.is_empty()
    }

    /// The bytes of the exact ranges that views wait for, without those of blocks that are waited for too.
    pub(super) fn awaited_ranges(&self) -> u64 {
        let mut len: u64 = 0;
        for ((no, start), want) in &self.range_wants {
            if want.views.is_empty() {
                continue;
            }
            for block in of_range(&(*start..want.end)) {
                if self.awaited_of_block((*no, block)) > 0 {
                    continue;
                }
                let from = start_of(block).max(*start);
                let to = start_of(block.saturating_add(1)).min(want.end);
                len = len.saturating_add(to.saturating_sub(from));
            }
        }
        len
    }

    /// Drop the ranges no view wants any more, and wake who waits for one of them: it asks for itself then.
    pub(super) fn drop_unwanted_ranges(&mut self) {
        let before = self.range_wants.len();
        self.range_wants
            .retain(|_, w| w.taken || !w.views.is_empty());
        if self.range_wants.len() != before {
            self.arrived_something();
        }
    }

    /// The view `view` wants none of its ranges any more.
    pub(super) fn drop_ranges_of(&mut self, view: u64) {
        for want in self.range_wants.values_mut() {
            want.views.remove(&view);
        }
    }

    /// The rank of the first range to fetch, as [State::rank] ranks blocks, and its key.
    pub(super) fn first_range(&self) -> Option<((u8, u64), (FileNo, u64))> {
        self.range_wants
            .iter()
            .filter(|(_, w)| !w.taken)
            .map(|(key, w)| ((0, u64::MAX.saturating_sub(w.asked)), *key))
            .min()
    }

    /// The request of the range `first` and of further ones of its file, the newest asks first: at most `max` ranges of
    /// `len_max` bytes together. None when the file is being closed.
    pub(super) fn take_ranges(
        &mut self,
        (no, first): (FileNo, u64),
        max: usize,
        len_max: u64,
    ) -> Option<Job> {
        let file = self.files.get(&no).and_then(|f| f.open.upgrade());
        let Some(file) = file else {
            self.range_wants.retain(|k, _| k.0 != no);
            return None;
        };
        let len_max = len_max.min(ANSWER);
        let waits = self.range_wants.range((no, 0)..=(no, u64::MAX));
        let mut waits: Vec<(u64, u64, u64)> = waits
            .filter(|(_, w)| !w.taken)
            .map(|((_, start), w)| (u64::MAX.saturating_sub(w.asked), *start, w.end))
            .collect();
        if max == 1 {
            // one range a request: only what lies around the first one goes with it
            waits.sort_unstable_by_key(|(_, start, _)| *start);
            waits.retain(|(_, start, _)| *start >= first);
        } else {
            waits.sort_unstable();
        }
        let mut taken: Vec<Range<u64>> = Vec::new();
        let mut len: u64 = 0;
        for (_, start, end) in waits {
            let range = start..end;
            if max == 1 {
                let joined = taken.last().is_none_or(|last| {
                    are_joined(last, &range, 1) && end.saturating_sub(first) <= len_max
                });
                if !joined {
                    break;
                }
            } else {
                len = len.saturating_add(end.saturating_sub(start));
                if !taken.is_empty() && (len > len_max || taken.len() >= max) {
                    break;
                }
            }
            taken.push(range);
        }
        for range in &taken {
            if let Some(want) = self.range_wants.get_mut(&(no, range.start)) {
                want.taken = true;
            }
        }
        taken.sort_unstable_by_key(|r| r.start);
        let mut ranges: Vec<Range<u64>> = Vec::with_capacity(taken.len());
        let mut left = ANSWER.saturating_sub(
            taken
                .iter()
                .fold(0, |n, r| n.saturating_add(r.end.saturating_sub(r.start))),
        );
        for range in taken {
            match ranges.last_mut() {
                Some(last)
                    if are_joined(last, &range, max)
                        && range.start.saturating_sub(last.end) <= left =>
                {
                    left = left.saturating_sub(range.start.saturating_sub(last.end));
                    last.end = range.end;
                }
                _ => ranges.push(range),
            }
        }
        Some(Job::Ranges { file, ranges })
    }

    /// Exact ranges came.
    pub(crate) fn ranges_came(&mut self, no: FileNo, came: Vec<Came>) {
        let Some(file) = self.files.get_mut(&no) else {
            return;
        };
        for Came {
            start,
            bytes,
            record,
        } in came
        {
            let len = wide(bytes.len());
            let range = start..start.saturating_add(len);
            let held = match record {
                Some(record) => Held::Disk {
                    record,
                    checked: true,
                },
                None => Held::Memory(Arc::new(bytes)),
            };
            if file.pieces.insert(Piece {
                range: range.clone(),
                held,
            }) && record.is_none()
            {
                self.spare_ranges.push_back((no, range));
                self.spare_ranges_len = self.spare_ranges_len.saturating_add(len);
            }
        }
        let wants = self.range_wants.range((no, 0)..=(no, u64::MAX));
        let done: Vec<_> = wants
            .filter(|((_, start), w)| w.taken && file.pieces.gaps(*start..w.end).is_empty())
            .map(|(key, _)| *key)
            .collect();
        self.news.push(super::News::Arrived(file.name.clone()));
        for key in done {
            self.range_wants.remove(&key);
        }
        while self.spare_ranges_len > HELD_RANGES_LEN_MAX
            && let Some((no, range)) = self.spare_ranges.pop_front()
        {
            let len = range.end.saturating_sub(range.start);
            self.spare_ranges_len = self.spare_ranges_len.saturating_sub(len);
            if let Some(file) = self.files.get_mut(&no) {
                file.pieces
                    .remove(&range, |held| matches!(held, Held::Memory(_)));
            }
        }
        self.arrived_something();
        self.drop_unwanted();
    }

    /// The request for `ranges` ended without them: those not dropped are fetched again.
    pub(super) fn ranges_failed(&mut self, no: FileNo, ranges: &[Range<u64>]) {
        for range in ranges {
            let wants = self
                .range_wants
                .range_mut((no, range.start)..(no, range.end));
            for (_, want) in wants {
                want.taken = false;
            }
        }
    }

    /// Nobody gets a range of file `no` any more.
    pub(super) fn drop_ranges_of_file(&mut self, no: FileNo) {
        self.range_wants.retain(|k, _| k.0 != no);
    }

    /// Forget what is in memory of the ranges of file `no`, which is closed.
    pub(super) fn close_ranges(&mut self, no: FileNo) {
        self.drop_ranges_of_file(no);
        self.spare_ranges.retain(|(of, _)| *of != no);
        self.spare_ranges_len = self.spare_ranges.iter().fold(0, |n, (_, r)| {
            n.saturating_add(r.end.saturating_sub(r.start))
        });
    }

    // what is here

    /// The piece of file `no` with the byte `at`.
    pub(crate) fn piece_at(&self, no: FileNo, at: u64) -> Option<Piece> {
        self.files.get(&no)?.pieces.at(at).cloned()
    }

    /// Take in the ranges the cache's records name, up to before record `next`.
    pub(crate) fn add_kept(&mut self, no: FileNo, kept: Vec<Kept>, next: u64) {
        let Some(file) = self.files.get_mut(&no) else {
            return;
        };
        file.records_read = file.records_read.max(next);
        for Kept { record, range } in kept {
            // what is in memory needs no check
            if file.pieces.gaps(range.clone()).is_empty() {
                continue;
            }
            let held = Held::Disk {
                record,
                checked: false,
            };
            file.pieces.insert(Piece { range, held });
        }
    }

    /// Up to before which record the ranges of file `no` were taken in.
    pub(crate) fn records_read(&self, no: FileNo) -> u64 {
        self.files.get(&no).map_or(0, |f| f.records_read)
    }

    pub(crate) fn set_piece_checked(&mut self, no: FileNo, range: &Range<u64>) {
        if let Some(file) = self.files.get_mut(&no) {
            file.pieces.set_checked(range);
        }
    }

    /// The piece on disk `kept` does not hold its bytes.
    pub(crate) fn forget_piece(&mut self, no: FileNo, kept: &Kept) {
        if let Some(file) = self.files.get_mut(&no) {
            file.pieces.remove(
                &kept.range,
                |held| matches!(held, Held::Disk { record, .. } if *record == kept.record),
            );
        }
    }
}
