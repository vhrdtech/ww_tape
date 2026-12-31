//! The item numbers a writer can't vouch for. Blocks of data lost in a hole may have held items of any track, so the
//! number after the last chunk known may have been given already: a track's next chunk is refused
//! ([DescribeError::ItemsUnproven](crate::DescribeError::ItemsUnproven)) until the caller states its number
//! ([TapeWriter::accept_next_item](crate::TapeWriter::accept_next_item)), unless a chunk or a close's row behind the
//! hole tells it. What is unknown goes on through closes, cuts and resumes: a close marks the rows it can't vouch for
//! as incomplete, and says that its writer met bytes it couldn't read.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use super::WriteError;
use crate::ItemNum;
use crate::index::TrackIdent;
use crate::piece::{Close, TrackRange};
use crate::reader::{ByteSource, ReadError, TapeReader};

/// Which tracks' item numbers are known, by the chunks placed and the holes met, in file order.
#[derive(Clone, Debug, Default)]
pub(crate) struct Items {
    /// Blocks of data were lost: only the tracks counted since are known
    lost: bool,
    /// The tracks a chunk or a row tells the next number of, since the last hole
    counted: BTreeSet<TrackIdent>,
    /// The tracks a close's row behind the last hole gives no chunk in the piece: their numbers are those of the
    /// pieces before
    passed: BTreeSet<TrackIdent>,
    /// The next numbers the caller stated, until the track's next chunk
    stated: BTreeMap<TrackIdent, ItemNum>,
    /// The track of the last chunk counted and what was stated of it before, or None when it was counted: a block with
    /// its id and other bytes takes its place
    undo: Option<(TrackIdent, Option<ItemNum>)>,
}

impl Items {
    /// Blocks of data are lost here that may have held items of any track.
    pub(crate) fn lose(&mut self) {
        *self = Self {
            lost: true,
            ..Self::default()
        };
    }

    /// A chunk or a row tells the next number of track `key`.
    pub(crate) fn count(&mut self, key: TrackIdent) {
        self.counted.insert(key);
        self.stated.remove(&key);
    }

    /// The complete row `row` of track `key` in a close tells its number.
    pub(crate) fn row(&mut self, key: TrackIdent, row: &TrackRange) {
        if row.chunks > 0 {
            self.count(key);
        } else {
            self.passed.insert(key);
        }
    }

    /// The chunk of track `key` is placed; with `replaced`, in place of the last one.
    pub(crate) fn placed(&mut self, key: TrackIdent, replaced: bool) {
        if replaced && let Some((k, stated)) = self.undo.take() {
            self.counted.remove(&k);
            self.stated.extend(stated.map(|n| (k, n)));
        }
        if !self.counted.contains(&key) {
            self.undo = Some((key, self.stated.get(&key).copied()));
            self.count(key);
        } else if !replaced {
            self.undo = None;
        }
    }

    /// Go on after `earlier`, the numbers of the pieces before.
    pub(crate) fn after(&mut self, earlier: &Self) {
        if self.lost {
            self.passed.retain(|key| !earlier.is_unproven(*key));
        } else {
            self.lost = earlier.lost;
            self.counted.extend(&earlier.counted);
            self.passed.extend(&earlier.passed);
        }
        for (key, next) in &earlier.stated {
            if !self.counted.contains(key) {
                self.stated.entry(*key).or_insert(*next);
            }
        }
    }

    /// Whether the number after the last known item of track `key` may have been given already.
    pub(crate) fn is_unproven(&self, key: TrackIdent) -> bool {
        let known = self.counted.contains(&key)
            || self.passed.contains(&key)
            || self.stated.contains_key(&key);
        self.lost && !known
    }

    /// The caller states that track `key` goes on at item `next`.
    pub(crate) fn state(&mut self, key: TrackIdent, next: ItemNum) {
        self.stated.insert(key, next);
    }

    /// The number the caller stated for track `key`.
    pub(crate) fn stated(&self, key: TrackIdent) -> Option<ItemNum> {
        self.stated.get(&key).copied()
    }
}

impl super::Newest {
    /// Take which item numbers the rows of piece `i`'s close tell: all of them, unless its writer met bytes it couldn't
    /// read and blocks of data are missing there. Then those of the tracks with a chunk behind the bytes, or a row
    /// that isn't marked incomplete.
    pub(crate) fn count_rows<B: ByteSource>(
        &mut self,
        reader: &TapeReader<B>,
        i: usize,
        (close, rows): (&Close, &[TrackRange]),
    ) -> Result<(), WriteError<B::Error>> {
        let hole = if close.unlisted_keys_unknown {
            reader.items_lost_to(i).map_err(WriteError::Read)?
        } else {
            None
        };
        let Some(end) = hole else {
            for r in rows.iter().filter(|r| r.chunks > 0) {
                self.items().count((r.track_id, r.owner));
            }
            return Ok(());
        };
        let behind: Vec<_> = match reader.entries(i) {
            Ok(entries) => entries
                .iter()
                .filter(|e| e.offset >= end && e.kind.is_chunk() && !e.repeat)
                .map(|e| (e.track_id, e.track()))
                .collect(),
            Err(ReadError::Source(e)) => return Err(WriteError::Read(ReadError::Source(e))),
            Err(_) => Vec::new(),
        };
        self.items().lose();
        for r in rows {
            let key = (r.track_id, r.owner);
            if behind.contains(&(r.track_id, Some(r.track_number))) {
                self.items().count(key);
            } else if !r.incomplete {
                self.items().row(key, r);
            }
        }
        Ok(())
    }
}
