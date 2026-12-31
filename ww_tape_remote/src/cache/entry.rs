//! [Entry]: one generation of one file in the cache.
//!
//! `hashes` starts with a header of 48 bytes: 8 bytes of [MAGIC], the 32 bytes of the entry's id and the number of
//! its last use. The record of block `b` follows at byte `48 + 36 * b`: the 32 bytes of its hash and its length as a
//! u32, little-endian. A record of length 0, which a hole in the file reads as, is no block.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use ww_tape_fs::positional::{read_file_at, write_file_at};

use super::{BlockCache, CacheError, Held, failed, open_or_create, ranges, try_alone};
use crate::blocks::{BLOCK, start_of, wide};
use crate::transport::Generation;

pub(super) const BLOCKS: &str = "blocks";
pub(super) const HASHES: &str = "hashes";
pub(super) const OPEN_LOCK: &str = "open.lock";
const WRITE_LOCK: &str = "write.lock";

const MAGIC: [u8; 8] = *b"WWTBLKS1";
pub(super) const HEADER_LEN: usize = 48;
/// Where the header holds the number of the last use.
const LAST_USE_AT: u64 = 40;
pub(super) const RECORD_LEN: usize = 36;

/// The id of an entry: a hash of what its bytes are.
pub(super) type EntryId = [u8; blake3::OUT_LEN];

/// The id of the file `name` at `generation` of the home and folder `scope`. Each part is hashed with its length, so
/// no two triples run into the same bytes.
fn entry_id(scope: &str, name: &str, generation: &Generation) -> EntryId {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&MAGIC);
    hasher.update(&BLOCK.to_le_bytes());
    for part in [scope.as_bytes(), name.as_bytes(), generation.as_bytes()] {
        hasher.update(&wide(part.len()).to_le_bytes());
        hasher.update(part);
    }
    *hasher.finalize().as_bytes()
}

/// Whether `name` is one an entry's folder has.
pub(super) fn is_name(name: &str) -> bool {
    name.len() == blake3::OUT_LEN * 2
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The number of the last use a header states.
pub(super) fn last_use(header: &[u8; HEADER_LEN]) -> u64 {
    header.last_chunk().map_or(0, |b| u64::from_le_bytes(*b))
}

/// The length a record states; None when it says there is no block.
pub(super) fn record_len(record: &[u8; RECORD_LEN]) -> Option<u64> {
    let len = u64::from(u32::from_le_bytes(*record.last_chunk()?));
    (1..=BLOCK).contains(&len).then_some(len)
}

/// Where the record of `block` lies.
fn record_at(block: u64) -> u64 {
    block
        .saturating_mul(wide(RECORD_LEN))
        .saturating_add(wide(HEADER_LEN))
}

/// What [Entry::load] found.
pub(crate) enum Loaded {
    /// The block's first bytes, as many as were kept, checked against their hash.
    Here(Vec<u8>),
    /// No block was kept.
    Absent,
    /// A record says a block was kept, and the bytes are not those: a crash, or damage.
    Damaged,
}

/// What became of a block given to [Entry::store].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    Kept,
    /// Another process keeps this file's blocks, there is no room, or the disk refused.
    NotKept,
    /// The file ends before this place, which was read from it: somebody cut it, so nothing checked before counts any
    /// more. No block is kept until [Entry::start_over] says that this was taken in.
    Cut(u64),
}

/// One generation of one file in the cache, open.
#[derive(Debug)]
pub(crate) struct Entry {
    cache: BlockCache,
    id: EntryId,
    dir: PathBuf,
    blocks: File,
    hashes: File,
    /// The exact ranges kept ([super::ranges]).
    ranges: File,
    /// Holds [OPEN_LOCK] shared, so no eviction takes the file.
    open: Option<File>,
    /// Holds [WRITE_LOCK]: set once this entry is the one that keeps blocks.
    writer: OnceLock<File>,
    /// The end of the furthest bytes known to be in `blocks`.
    reached: AtomicU64,
    /// How often `blocks` was found cut. What was checked before the last time doesn't count.
    cuts: AtomicU64,
    /// The disk failed: nothing more is kept.
    broken: AtomicBool,
    /// Another generation took the file's name: the first to be evicted once closed.
    replaced: AtomicBool,
}

impl BlockCache {
    /// The entry of the file `name` at `generation` of `scope`, created when it isn't there.
    pub(crate) fn entry(
        &self,
        scope: &str,
        name: &str,
        generation: &Generation,
    ) -> Result<Entry, CacheError> {
        let id = entry_id(scope, name, generation);
        let held = self.hold()?;
        let dir = self
            .0
            .dir
            .join(blake3::Hash::from_bytes(id).to_hex().as_str());
        std::fs::create_dir_all(&dir).map_err(failed("creating the file's folder", &dir))?;
        let path = dir.join(OPEN_LOCK);
        let open = open_or_create(&path)?;
        // waits for nobody: only an eviction takes it alone, with the folder held
        open.lock_shared()
            .map_err(failed("locking the file", &path))?;
        let writer = write_lock(&dir)?;
        let mut hashes = open_or_create(&dir.join(HASHES))?;
        if writer.is_some() && !header_is(&hashes, &id) {
            // new or not readable: both files start anew under their names, so a reader that has the old ones open
            // never sees them change
            for name in [BLOCKS, HASHES, ranges::RANGES] {
                let path = dir.join(name);
                match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(failed("removing the file", &path)(e));
                    }
                    _ => {}
                }
            }
            let path = dir.join(HASHES);
            hashes = open_or_create(&path)?;
            let header: [&[u8]; 3] = [&MAGIC, &id, &[0; 8]];
            write_file_at(&hashes, 0, &header.concat())
                .map_err(failed("writing the file", &path))?;
        }
        let ranges = ranges::open(&dir, &id, writer.is_some())?;
        let number = held.next_use()?;
        write_file_at(&hashes, LAST_USE_AT, &number.to_le_bytes())
            .map_err(failed("writing the file", &dir.join(HASHES)))?;
        let blocks = open_or_create(&dir.join(BLOCKS))?;
        // made last: an entry's drop takes the folder, which is held here, so nothing may fail once there is one
        Ok(Entry {
            cache: self.clone(),
            id,
            dir,
            blocks,
            hashes,
            ranges,
            open: Some(open),
            writer: writer.map_or_else(OnceLock::new, OnceLock::from),
            reached: AtomicU64::new(0),
            cuts: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            replaced: AtomicBool::new(false),
        })
    }
}

/// The lock of the one that keeps blocks in `dir`; None while another has it.
fn write_lock(dir: &std::path::Path) -> Result<Option<File>, CacheError> {
    let path = dir.join(WRITE_LOCK);
    let file = open_or_create(&path)?;
    Ok(try_alone(&file, &path)?.then_some(file))
}

fn header_is(hashes: &File, id: &EntryId) -> bool {
    let mut header = [0; HEADER_LEN];
    read_file_at(hashes, 0, &mut header).is_ok()
        && header.starts_with(&MAGIC)
        && header
            .get(MAGIC.len()..)
            .is_some_and(|rest| rest.starts_with(id))
}

impl Entry {
    /// The hash that vouches for `bytes` as the first bytes of `block`.
    fn hash(&self, block: u64, bytes: &[u8]) -> blake3::Hash {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.id);
        hasher.update(&block.to_le_bytes());
        hasher.update(&wide(bytes.len()).to_le_bytes());
        hasher.update(bytes);
        hasher.finalize()
    }

    /// The record of `block`: zeros, which say there is no block, where the file doesn't reach.
    fn record(&self, block: u64) -> [u8; RECORD_LEN] {
        let mut record = [0; RECORD_LEN];
        match read_file_at(&self.hashes, record_at(block), &mut record) {
            Ok(()) => record,
            Err(e) => {
                self.disk_failed(&e);
                [0; RECORD_LEN]
            }
        }
    }

    /// The bytes kept of `block`, read and checked against their hash.
    pub(crate) fn load(&self, block: u64) -> Loaded {
        let record = self.record(block);
        let Some(len) = record_len(&record) else {
            return Loaded::Absent;
        };
        let mut bytes = vec![0; crate::blocks::narrow(len)];
        let start = start_of(block);
        if let Err(e) = read_file_at(&self.blocks, start, &mut bytes) {
            self.disk_failed(&e);
            return Loaded::Damaged;
        }
        if !record.starts_with(self.hash(block, &bytes).as_bytes()) {
            return Loaded::Damaged;
        }
        self.reached
            .fetch_max(start.saturating_add(len), Ordering::SeqCst);
        Loaded::Here(bytes)
    }

    /// Fill `buf` from `offset` of the file, bytes of blocks or ranges that were loaded or stored before; whether it could.
    pub(crate) fn read(&self, offset: u64, buf: &mut [u8]) -> bool {
        match read_file_at(&self.blocks, offset, buf) {
            Ok(()) => true,
            Err(e) => {
                self.disk_failed(&e);
                false
            }
        }
    }

    /// Keep `bytes` as the first bytes of `block`. The first `on_disk` of them are in the file already, loaded or
    /// stored before, and are not written again.
    pub(crate) fn store(&self, block: u64, on_disk: usize, bytes: &[u8]) -> Stored {
        if self.is_broken() {
            return Stored::NotKept;
        }
        // a disk that refuses costs only the keeping: the bytes are in memory for whoever asked
        self.try_store(block, on_disk, bytes)
            .unwrap_or(Stored::NotKept)
    }

    fn try_store(&self, block: u64, on_disk: usize, bytes: &[u8]) -> Result<Stored, CacheError> {
        let held = self.cache.hold()?;
        if !self.keeps()? {
            return Ok(Stored::NotKept);
        }
        if let Some(reached) = self.cut_before()? {
            return Ok(Stored::Cut(reached));
        }
        let path = self.dir.join(BLOCKS);
        let old = record_len(&self.record(block)).unwrap_or(0);
        if !held.take_room(old, wide(bytes.len()))? {
            return Ok(Stored::NotKept);
        }
        let start = start_of(block);
        let new = bytes.get(on_disk..).unwrap_or(&[]);
        write_file_at(&self.blocks, start.saturating_add(wide(on_disk)), new)
            .map_err(failed("writing the file", &path))?;
        self.reached
            .fetch_max(start.saturating_add(wide(bytes.len())), Ordering::SeqCst);
        self.write_record(block, bytes)?;
        Ok(Stored::Kept)
    }

    /// Up to where bytes were known to be in the file, when it ends before that: a write past the new end would leave a
    /// hole where checked bytes were.
    pub(super) fn cut_before(&self) -> Result<Option<u64>, CacheError> {
        let path = self.dir.join(BLOCKS);
        let len = self
            .blocks
            .metadata()
            .map_err(failed("reading the file's length", &path))?
            .len();
        let reached = self.reached.load(Ordering::SeqCst);
        Ok((len < reached).then_some(reached))
    }

    /// Bytes up to `end` are known to be in the file.
    pub(super) fn reach(&self, end: u64) {
        self.reached.fetch_max(end, Ordering::SeqCst);
    }

    pub(super) fn id(&self) -> &EntryId {
        &self.id
    }

    pub(super) fn cache(&self) -> &BlockCache {
        &self.cache
    }

    pub(super) fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// The file with the bytes of the blocks and the ranges.
    pub(super) fn block_file(&self) -> &File {
        &self.blocks
    }

    /// The file with the records of the ranges.
    pub(super) fn ranges(&self) -> &File {
        &self.ranges
    }

    /// Whether the disk failed, so that nothing more is kept.
    pub(super) fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// The file of the blocks, to be mapped.
    #[cfg(any(unix, windows))]
    pub(crate) fn blocks(&self) -> &File {
        &self.blocks
    }

    /// Make the file of the blocks at least `len` long, a hole where no block is; [Stored::Cut] as [Self::store]
    /// says it, with the file left as it is.
    ///
    /// Refused when another process keeps the blocks and the file is shorter than its records say. That process finds
    /// a cut by the length, which would hide it.
    #[cfg(any(unix, windows))]
    pub(crate) fn extend(&self, len: u64) -> Result<Stored, CacheError> {
        let path = self.dir.join(BLOCKS);
        let _held = self.cache.hold()?;
        let sole = self.keeps()?;
        let there = self
            .blocks
            .metadata()
            .map_err(failed("reading the file's length", &path))?
            .len();
        let reached = self.reached.load(Ordering::SeqCst);
        if there < reached {
            return Ok(Stored::Cut(reached));
        }
        if there >= len {
            return Ok(Stored::Kept);
        }
        if !sole && there < self.recorded_end()? {
            let error = io::Error::from(io::ErrorKind::UnexpectedEof);
            return Err(failed("mapping the file, which was cut", &path)(error));
        }
        self.blocks
            .set_len(len)
            .map_err(failed("making the file longer", &path))?;
        Ok(Stored::Kept)
    }

    /// The end of the furthest block a record was ever written of, `hashes` ends with that record, or of the furthest range
    /// kept.
    #[cfg(any(unix, windows))]
    fn recorded_end(&self) -> Result<u64, CacheError> {
        let path = self.dir.join(HASHES);
        let len = self
            .hashes
            .metadata()
            .map_err(failed("reading the file's length", &path))?
            .len();
        let records = len
            .saturating_sub(wide(HEADER_LEN))
            .checked_div(wide(RECORD_LEN))
            .unwrap_or(0);
        let (ranges, _) = self.kept_ranges(0);
        let ranges_end = ranges.iter().map(|kept| kept.range.end).max().unwrap_or(0);
        let Some(last) = records.checked_sub(1) else {
            return Ok(ranges_end);
        };
        let bytes = record_len(&self.record(last)).unwrap_or(0);
        Ok(start_of(last).saturating_add(bytes).max(ranges_end))
    }

    /// Nothing checked before the cut told as `Stored::Cut(reached)` is known any more: blocks may be kept again, also
    /// past the new end. Call it with the lock held under which what is known was forgotten.
    pub(crate) fn start_over(&self, reached: u64) {
        self.cuts.fetch_add(1, Ordering::SeqCst);
        // when it differs, another thread was told of the same cut and started over before
        self.reached
            .compare_exchange(reached, 0, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
    }

    /// Changes when the file was found cut: what was read or checked between two calls that differ may be a hole.
    pub(crate) fn cuts(&self) -> u64 {
        self.cuts.load(Ordering::SeqCst)
    }

    /// Say that `bytes`, which are in the file, are `block`'s first ones.
    fn write_record(&self, block: u64, bytes: &[u8]) -> Result<(), CacheError> {
        let path = self.dir.join(HASHES);
        let len = u32::try_from(bytes.len())
            .map_err(|e| failed("writing the file", &path)(io::Error::other(e)))?;
        let hash = self.hash(block, bytes);
        let len = len.to_le_bytes();
        let record: [&[u8]; 2] = [hash.as_bytes(), &len];
        write_file_at(&self.hashes, record_at(block), &record.concat())
            .map_err(failed("writing the file", &path))
    }

    /// Whether this entry keeps blocks: it does once no other process that has the file open does.
    pub(super) fn keeps(&self) -> Result<bool, CacheError> {
        if self.writer.get().is_some() {
            return Ok(true);
        }
        let Some(lock) = write_lock(&self.dir)? else {
            return Ok(false);
        };
        // a second thread can't come here with a lock of its own: the folder is held
        Ok(self.writer.set(lock).is_ok())
    }

    /// Whether blocks absent now can only come through this entry.
    pub(crate) fn is_writer(&self) -> bool {
        self.writer.get().is_some()
    }

    /// Another generation has the file's name now.
    pub(crate) fn set_replaced(&self) {
        self.replaced.store(true, Ordering::Relaxed);
    }

    /// Stop keeping blocks when `error` is the disk's. A file that ends early is only cut.
    pub(super) fn disk_failed(&self, error: &io::Error) {
        if error.kind() != io::ErrorKind::UnexpectedEof {
            self.broken.store(true, Ordering::Relaxed);
        }
    }

    /// Number this use, the last one: after every file used until now, or before all when it was replaced.
    fn end_use(&self, held: &Held<'_>) -> Result<(), CacheError> {
        let number = if self.replaced.load(Ordering::Relaxed) {
            0
        } else {
            held.next_use()?
        };
        write_file_at(&self.hashes, LAST_USE_AT, &number.to_le_bytes())
            .map_err(failed("writing the file", &self.dir.join(HASHES)))
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // held to the end: who opens the file next, or looks for room, finds it closed for good
        let held = self.cache.hold().ok();
        if let Some(held) = &held {
            // a use that can't be numbered keeps the number of the open: the file is only evicted sooner
            self.end_use(held).ok();
        }
        drop(self.writer.take());
        drop(self.open.take());
        self.cache.may_have_room();
    }
}
