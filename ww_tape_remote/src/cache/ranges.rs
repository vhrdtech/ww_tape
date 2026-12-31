//! The exact ranges kept of a file, beside its blocks.
//!
//! `ranges` starts with a header of 40 bytes: 8 bytes of [MAGIC] and the entry's id. Record `n` follows at byte
//! `40 + 48 * n`: where the range starts as a u64, its length as a u32, both little-endian, four zeros and the 32 bytes of
//! its hash. A record of length 0 is no range.
//!
//! The bytes lie in `blocks` at their own offsets and are written before their record, as those of a block are. Only a
//! record vouches for them, never the one of a block: the record of the block around a range says nothing of it. So a
//! process of a version that knows no ranges takes the block for absent and fetches it whole.

use core::ops::Range;
use std::fs::File;
use std::path::Path;

use ww_tape_fs::positional::{read_file_at, write_file_at};

use super::entry::{BLOCKS, Entry, EntryId, Loaded, Stored};
use super::{CacheError, failed, open_or_create};
use crate::blocks::{narrow, wide};
use crate::serve::ANSWER;
use crate::transport::FILE_LEN_MAX;

pub(super) const RANGES: &str = "ranges";
const MAGIC: [u8; 8] = *b"WWTRNGS1";
const HEADER_LEN: usize = 40;
const RECORD_LEN: usize = 48;
/// Where a record holds the hash.
const HASH_AT: usize = 16;

/// The most ranges kept of a file: their records are read whole when it is opened, 3 MiB.
pub(crate) const RECORDS_MAX: u64 = 1 << 16;

/// A range that a record names, not checked yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) record: u64,
    pub(crate) range: Range<u64>,
}

/// Where record `n` lies.
fn record_at(n: u64) -> u64 {
    n.saturating_mul(wide(RECORD_LEN))
        .saturating_add(wide(HEADER_LEN))
}

/// The range a record names; None when it names none, or one no file has.
fn range_of(record: &[u8; RECORD_LEN]) -> Option<Range<u64>> {
    let start = u64::from_le_bytes(*record.first_chunk()?);
    let len = u64::from(u32::from_le_bytes(*record.get(8..)?.first_chunk()?));
    let end = start.checked_add(len)?;
    ((1..=ANSWER).contains(&len) && end <= FILE_LEN_MAX).then_some(start..end)
}

/// The records of `file` from number `from` on, each with its number.
fn records(file: &File, from: u64) -> Vec<(u64, [u8; RECORD_LEN])> {
    let end = file.metadata().map_or(0, |m| m.len());
    let count = end
        .saturating_sub(wide(HEADER_LEN))
        .checked_div(wide(RECORD_LEN))
        .unwrap_or(0)
        .min(RECORDS_MAX);
    let mut bytes = vec![0; narrow(count.saturating_sub(from)).saturating_mul(RECORD_LEN)];
    if bytes.is_empty() || read_file_at(file, record_at(from), &mut bytes).is_err() {
        return Vec::new();
    }
    let (records, _) = bytes.as_chunks();
    (from..).zip(records.iter().copied()).collect()
}

/// The bytes of the ranges that the file `path` names. They count beside the blocks, also where a block was kept over one
/// later, so a file never counts for less than it holds.
pub(super) fn count(path: &Path) -> u64 {
    let Ok(file) = File::open(path) else { return 0 };
    let ranges = records(&file, 0);
    let ranges = ranges.iter().filter_map(|(_, record)| range_of(record));
    ranges.fold(0, |n, r| n.saturating_add(r.end.saturating_sub(r.start)))
}

/// The file of the ranges in `dir`, of the entry `id`. When `sole`, one that is new or another's starts anew.
pub(super) fn open(dir: &Path, id: &EntryId, sole: bool) -> Result<File, CacheError> {
    let path = dir.join(RANGES);
    let file = open_or_create(&path)?;
    if sole && !header_is(&file, id) {
        file.set_len(0).map_err(failed("cutting the file", &path))?;
        write_header(&file, id).map_err(failed("writing the file", &path))?;
    }
    Ok(file)
}

fn write_header(file: &File, id: &EntryId) -> std::io::Result<()> {
    let header: [&[u8]; 2] = [&MAGIC, id];
    write_file_at(file, 0, &header.concat())
}

fn header_is(file: &File, id: &EntryId) -> bool {
    let mut header = [0; HEADER_LEN];
    read_file_at(file, 0, &mut header).is_ok()
        && header.strip_prefix(&MAGIC).is_some_and(|rest| rest == id)
}

impl Entry {
    /// The hash that vouches for `bytes` as those from `start` on.
    fn range_hash(&self, start: u64, bytes: &[u8]) -> blake3::Hash {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&MAGIC);
        hasher.update(self.id());
        hasher.update(&start.to_le_bytes());
        hasher.update(&wide(bytes.len()).to_le_bytes());
        hasher.update(bytes);
        hasher.finalize()
    }

    /// The ranges that the records from number `from` on name, none checked, and the number after the last record.
    pub(crate) fn kept_ranges(&self, from: u64) -> (Vec<Kept>, u64) {
        if !header_is(self.ranges(), self.id()) {
            return (Vec::new(), from);
        }
        let records = records(self.ranges(), from);
        let next = records
            .last()
            .map_or(from, |(record, _)| record.saturating_add(1));
        let kept = |(record, bytes): (u64, [u8; RECORD_LEN])| {
            let range = range_of(&bytes)?;
            Some(Kept { record, range })
        };
        (records.into_iter().filter_map(kept).collect(), next)
    }

    /// The bytes of `kept`, read and checked against their hash.
    pub(crate) fn load_range(&self, kept: &Kept) -> Loaded {
        let mut record = [0; RECORD_LEN];
        if let Err(e) = read_file_at(self.ranges(), record_at(kept.record), &mut record) {
            self.disk_failed(&e);
            return Loaded::Damaged;
        }
        // another process may have taken the record back
        if range_of(&record).as_ref() != Some(&kept.range) {
            return Loaded::Absent;
        }
        let start = kept.range.start;
        let mut bytes = vec![0; narrow(kept.range.end.saturating_sub(start))];
        if !self.read(start, &mut bytes) {
            return Loaded::Damaged;
        }
        let hash = self.range_hash(start, &bytes);
        if record.get(HASH_AT..) != Some(hash.as_bytes().as_slice()) {
            return Loaded::Damaged;
        }
        self.reach(kept.range.end);
        Loaded::Here(bytes)
    }

    /// Keep `ranges`, each with where its bytes start, and give the number of each one's record. None are kept when any
    /// can't be: another process keeps the file's bytes, there is no room for all, or the disk refused.
    pub(crate) fn store_ranges(&self, ranges: &[(u64, &[u8])]) -> (Stored, Vec<u64>) {
        let not_kept = (Stored::NotKept, Vec::new());
        if self.is_broken() {
            return not_kept;
        }
        self.try_store_ranges(ranges).unwrap_or(not_kept)
    }

    fn try_store_ranges(&self, ranges: &[(u64, &[u8])]) -> Result<(Stored, Vec<u64>), CacheError> {
        let held = self.cache().hold()?;
        if !self.keeps()? {
            return Ok((Stored::NotKept, Vec::new()));
        }
        if let Some(reached) = self.cut_before()? {
            return Ok((Stored::Cut(reached), Vec::new()));
        }
        let path = self.dir().join(RANGES);
        let file = self.ranges();
        if !header_is(file, self.id()) {
            // left by a process that ended before it wrote it, while another one kept the bytes
            file.set_len(0).map_err(failed("cutting the file", &path))?;
            write_header(file, self.id()).map_err(failed("writing the file", &path))?;
        }
        let len = file
            .metadata()
            .map_err(failed("reading the file's length", &path))?
            .len();
        // a record cut short by a crash is written over by the next
        let first = len
            .saturating_sub(wide(HEADER_LEN))
            .checked_div(wide(RECORD_LEN))
            .unwrap_or(0);
        let bytes = ranges
            .iter()
            .fold(0_u64, |n, (_, bytes)| n.saturating_add(wide(bytes.len())));
        if first.saturating_add(wide(ranges.len())) > RECORDS_MAX || !held.take_room(0, bytes)? {
            return Ok((Stored::NotKept, Vec::new()));
        }
        let blocks = self.dir().join(BLOCKS);
        let mut records = Vec::with_capacity(ranges.len().saturating_mul(RECORD_LEN));
        for (start, bytes) in ranges {
            write_file_at(self.block_file(), *start, bytes)
                .map_err(failed("writing the file", &blocks))?;
            self.reach(start.saturating_add(wide(bytes.len())));
            let len = u32::try_from(bytes.len())
                .map_err(|e| failed("writing the file", &path)(std::io::Error::other(e)))?;
            records.extend_from_slice(&start.to_le_bytes());
            records.extend_from_slice(&len.to_le_bytes());
            records.extend_from_slice(&[0; 4]);
            records.extend_from_slice(self.range_hash(*start, bytes).as_bytes());
        }
        write_file_at(file, record_at(first), &records)
            .map_err(failed("writing the file", &path))?;
        let numbers = (first..).take(ranges.len()).collect();
        Ok((Stored::Kept, numbers))
    }

    /// Take back the record of `kept`, whose bytes are damaged. A disk that refuses leaves it to be found damaged again.
    pub(crate) fn drop_range(&self, kept: &Kept) {
        if self.is_writer() {
            write_file_at(self.ranges(), record_at(kept.record), &[0; RECORD_LEN]).ok();
        }
    }
}
