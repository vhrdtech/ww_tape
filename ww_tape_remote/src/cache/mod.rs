//! [BlockCache]: the blocks fetched, kept in a folder on disk under one limit.
//!
//! ```text
//! folder.lock      held for each change of the folder: an open, a block kept, an eviction
//! list-<64 hex digits>  the files of one scope as last listed ([list])
//! totals           the bytes kept and the next use number
//! <64 hex digits>/ one generation of one file, named by a hash of who has it, its name and its generation
//!     blocks       the file's bytes at their own offsets, sparse
//!     hashes       a header, then a record per block: its BLAKE3 hash and its length
//!     ranges       a header, then a record per exact range: where it lies and its hash ([ranges])
//!     open.lock    shared by whoever has the file open; an eviction takes it alone, or passes the file over
//!     write.lock   held by the one that keeps new blocks
//! ```
//!
//! **What is here.** The hash record alone says so. The bytes are written first and the record after them,
//! and nothing is synced: whatever a crash leaves of the two, the record is missing or doesn't match, and the block
//! is fetched again. The hash covers the file's id, the block's number and its length too, so a record never vouches
//! for another place.
//!
//! **The limit** counts the bytes of the blocks and ranges kept, not the length of a sparse file. A block that would pass it
//! first evicts whole files, the one used longest ago first, and never one that is open in any process. When only
//! open files are left, the block isn't kept. Uses are numbered, so no clock decides the order.

pub(crate) mod entry;
pub(crate) mod list;
pub(crate) mod ranges;

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};
use std::fs::{File, TryLockError};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use exact_units::Bytes;
use ww_tape_fs::positional::{read_file_at, write_file_at};

use crate::blocks::BLOCK;
use crate::transport::FILE_LEN_MAX;

/// The file whose lock is held for each change of the folder.
const FOLDER_LOCK: &str = "folder.lock";
/// The file of [Totals].
const TOTALS: &str = "totals";
/// The length of [Totals] on disk: two numbers and the start of their hash.
const TOTALS_LEN: usize = 24;
/// Blocks not kept for want of room before the folder is searched for room again: a search reads every hash file.
const REFUSED_BEFORE_SEARCH: u32 = 64;

/// Using the cache's folder failed: what was being done and to which file.
#[derive(Debug)]
pub struct CacheError {
    pub what: &'static str,
    pub path: PathBuf,
    pub error: io::Error,
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {}: {}",
            self.path.display(),
            self.what,
            self.error.kind()
        )
    }
}

impl core::error::Error for CacheError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// A [CacheError] of `what` on `path`.
pub(crate) fn failed(what: &'static str, path: &Path) -> impl FnOnce(io::Error) -> CacheError {
    move |error| CacheError {
        what,
        path: path.to_path_buf(),
        error,
    }
}

/// What a cache's folder holds.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CacheUse {
    /// The bytes of the blocks kept.
    pub kept: Bytes<u64>,
    /// The files with a place in the folder, one per generation.
    pub files: usize,
}

/// A folder that keeps blocks of remote files, under one limit.
///
/// Several [crate::RemoteFolder]s and several processes may share it. Of those that have one file open, one keeps
/// its new blocks, and the others read what is there.
#[derive(Clone, Debug)]
pub struct BlockCache(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    limit: u64,
    /// Blocks still to refuse without a search ([REFUSED_BEFORE_SEARCH]).
    full: AtomicU32,
}

impl BlockCache {
    /// The cache in the folder `dir`, created when it isn't there, which keeps at most `limit` bytes of blocks.
    ///
    /// What the folder holds is counted, and files used longest ago go when it is over the limit. Use a folder of its
    /// own: other files in it stay untouched, and entries named by 64 hex digits are the cache's.
    pub fn open(dir: &Path, limit: Bytes<u64>) -> Result<Self, CacheError> {
        std::fs::create_dir_all(dir).map_err(failed("creating the cache's folder", dir))?;
        let cache = Self(Arc::new(Inner {
            dir: dir.to_path_buf(),
            limit: limit.get(),
            full: AtomicU32::new(0),
        }));
        cache.hold()?.make_room(0)?;
        Ok(cache)
    }

    /// What the folder holds now, counted.
    pub fn usage(&self) -> Result<CacheUse, CacheError> {
        Ok(use_of(&self.hold()?.scan()?))
    }

    /// Remove every file that nobody has open and the lists of files, and say what is left.
    ///
    /// A folder open now keeps its list again at the next change.
    pub fn clear(&self) -> Result<CacheUse, CacheError> {
        let held = self.hold()?;
        for found in held.scan()? {
            remove(&held, &found.dir)?;
        }
        list::remove_lists(&held)?;
        let left = held.scan()?;
        held.set_totals(totals_of(&left))?;
        Ok(use_of(&left))
    }

    /// The folder, held by this caller alone until the value is dropped. Each call opens the lock file anew, so
    /// threads of one process keep each other out too.
    fn hold(&self) -> Result<Held<'_>, CacheError> {
        let path = self.0.dir.join(FOLDER_LOCK);
        let lock = open_or_create(&path)?;
        lock.lock()
            .map_err(failed("locking the cache's folder", &path))?;
        Ok(Held {
            cache: &self.0,
            _lock: lock,
        })
    }

    /// A file was closed: room may be found again.
    fn may_have_room(&self) {
        self.0.full.store(0, Ordering::Relaxed);
    }
}

/// The file `path`, opened to read and write, created when it isn't there.
fn open_or_create(path: &Path) -> Result<File, CacheError> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(failed("opening the file", path))
}

/// Whether the lock of `file` is now held alone: false while another holds it.
fn try_alone(file: &File, path: &Path) -> Result<bool, CacheError> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(failed("locking the file", path)(e)),
    }
}

/// What the folder keeps of itself, so that keeping a block counts nothing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Totals {
    kept: u64,
    /// The number the next use gets.
    next_use: u64,
}

impl Totals {
    fn to_bytes(self) -> [u8; TOTALS_LEN] {
        let mut out = [0; TOTALS_LEN];
        let numbers = [self.kept.to_le_bytes(), self.next_use.to_le_bytes()].concat();
        let hash = blake3::hash(&numbers);
        for (to, from) in out.iter_mut().zip(numbers.iter().chain(hash.as_bytes())) {
            *to = *from;
        }
        out
    }

    /// None when the bytes are not what [Self::to_bytes] writes.
    fn from_bytes(bytes: &[u8; TOTALS_LEN]) -> Option<Self> {
        let totals = Self {
            kept: u64::from_le_bytes(*bytes.first_chunk()?),
            next_use: u64::from_le_bytes(*bytes.get(8..)?.first_chunk()?),
        };
        (totals.to_bytes() == *bytes).then_some(totals)
    }
}

/// A file of the cache as a scan finds it.
struct Found {
    dir: PathBuf,
    kept: u64,
    last_use: u64,
}

fn totals_of(found: &[Found]) -> Totals {
    Totals {
        kept: found.iter().fold(0, |n, f| n.saturating_add(f.kept)),
        next_use: found
            .iter()
            .map(|f| f.last_use)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
    }
}

fn use_of(found: &[Found]) -> CacheUse {
    CacheUse {
        kept: Bytes::new(totals_of(found).kept),
        files: found.len(),
    }
}

/// The cache's folder while this caller alone changes it.
struct Held<'a> {
    cache: &'a Inner,
    _lock: File,
}

impl Held<'_> {
    /// The totals, counted again when their file is missing or damaged.
    fn totals(&self) -> Result<Totals, CacheError> {
        let path = self.cache.dir.join(TOTALS);
        let mut bytes = [0; TOTALS_LEN];
        let file = open_or_create(&path)?;
        let read = read_file_at(&file, 0, &mut bytes);
        match read.ok().and_then(|()| Totals::from_bytes(&bytes)) {
            Some(totals) => Ok(totals),
            None => Ok(totals_of(&self.scan()?)),
        }
    }

    fn set_totals(&self, totals: Totals) -> Result<(), CacheError> {
        let path = self.cache.dir.join(TOTALS);
        let file = open_or_create(&path)?;
        write_file_at(&file, 0, &totals.to_bytes()).map_err(failed("writing the file", &path))
    }

    /// The number of a new use.
    fn next_use(&self) -> Result<u64, CacheError> {
        let totals = self.totals()?;
        self.set_totals(Totals {
            next_use: totals.next_use.saturating_add(1),
            ..totals
        })?;
        Ok(totals.next_use)
    }

    /// Every file of the cache, with what its hash records say.
    fn scan(&self) -> Result<Vec<Found>, CacheError> {
        let dir = &self.cache.dir;
        let what = "listing the cache's folder";
        let mut found = Vec::new();
        for item in std::fs::read_dir(dir).map_err(failed(what, dir))? {
            let item = item.map_err(failed(what, dir))?;
            let named = item.file_name().to_str().is_some_and(entry::is_name);
            if named && item.file_type().map_err(failed(what, dir))?.is_dir() {
                found.push(count(item.path()));
            }
        }
        Ok(found)
    }

    /// Evict files until `more` bytes fit under the limit or only open files are left, and count what stays.
    fn make_room(&self, more: u64) -> Result<Totals, CacheError> {
        let mut found = self.scan()?;
        let mut totals = totals_of(&found);
        found.sort_by(|a, b| (a.last_use, &a.dir).cmp(&(b.last_use, &b.dir)));
        for file in &found {
            if totals.kept.saturating_add(more) <= self.cache.limit {
                break;
            }
            if remove(self, &file.dir)? {
                totals.kept = totals.kept.saturating_sub(file.kept);
            }
        }
        self.set_totals(totals)?;
        Ok(totals)
    }

    /// Count `new` bytes in the place of `old` ones, with room made for them; false when they don't fit.
    fn take_room(&self, old: u64, new: u64) -> Result<bool, CacheError> {
        let more = new.saturating_sub(old);
        let mut totals = self.totals()?;
        if totals.kept.saturating_add(more) > self.cache.limit {
            let full = &self.cache.full;
            // read and written with the folder held, so no other thread counts in between
            if let Some(left) = full.load(Ordering::Relaxed).checked_sub(1) {
                full.store(left, Ordering::Relaxed);
                return Ok(false);
            }
            totals = self.make_room(more)?;
            if totals.kept.saturating_add(more) > self.cache.limit {
                full.store(REFUSED_BEFORE_SEARCH, Ordering::Relaxed);
                return Ok(false);
            }
        }
        totals.kept = totals.kept.saturating_sub(old).saturating_add(new);
        self.set_totals(totals)?;
        Ok(true)
    }
}

/// Remove the file in `dir` of the folder `_held` unless someone has it open; whether it is gone.
fn remove(_held: &Held<'_>, dir: &Path) -> Result<bool, CacheError> {
    let path = dir.join(entry::OPEN_LOCK);
    let lock = open_or_create(&path)?;
    if !try_alone(&lock, &path)? {
        return Ok(false);
    }
    // closed before the folder goes, as Windows asks; an open waits for the folder's lock, held here
    drop(lock);
    // a file that can't be removed stays counted, and the next one is tried
    Ok(std::fs::remove_dir_all(dir).is_ok())
}

/// The file of the cache in `dir`, with the bytes its records count. One that doesn't read counts what did.
fn count(dir: PathBuf) -> Found {
    let mut found = Found {
        dir,
        kept: 0,
        last_use: 0,
    };
    found.kept = ranges::count(&found.dir.join(ranges::RANGES));
    let Ok(file) = File::open(found.dir.join(entry::HASHES)) else {
        return found;
    };
    let mut from = BufReader::new(file);
    let mut header = [0; entry::HEADER_LEN];
    if from.read_exact(&mut header).is_err() {
        return found;
    }
    found.last_use = entry::last_use(&header);
    let mut record = [0; entry::RECORD_LEN];
    for _ in 0..FILE_LEN_MAX / BLOCK {
        if from.read_exact(&mut record).is_err() {
            break;
        }
        let len = entry::record_len(&record).unwrap_or(0);
        found.kept = found.kept.saturating_add(len);
    }
    found
}
