//! Tapes of another machine, read through a home in memory ([home]) and a block cache in a scratch folder.
//!
//! No outcome depends on time: a test waits for what it caused, [LONG] only ends one that hangs, and a transport that
//! is to stay silent waits at the home's gate until the test opens it.

mod between;
mod book;
mod cache;
mod crashes;
mod eviction;
mod follow;
mod growth;
mod home;
mod mapped;
mod offline;
mod ranges;
mod reads;

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use exact_units::{Bytes, Minutes};
use ww_tape::ByteSource;
use ww_tape_remote::{
    BLOCK_LEN, BlockCache, Reading, RemoteError, RemoteFile, RemoteFolder, RemoteOptions,
};

use crate::pieces::scratch;
use home::Home;

const BLOCK: u64 = BLOCK_LEN.get();
/// Longer than any test runs.
const LONG: Duration = Duration::from_secs(600);
const WAIT: Reading = Reading::Wait(LONG);
/// A limit no test reaches by accident.
const ROOMY: Bytes<u64> = Bytes::new(1 << 30);

/// `len` bytes with no zeros to mistake a hole for, others for each `seed`.
fn noise(seed: u8, len: u64) -> Vec<u8> {
    let mut out = vec![0; len as usize];
    blake3::Hasher::new()
        .update(&[seed])
        .finalize_xof()
        .fill(&mut out);
    for b in &mut out {
        *b |= 1;
    }
    out
}

/// A file of four blocks and a bit.
fn small(seed: u8) -> Vec<u8> {
    noise(seed, 4 * BLOCK + 1000)
}

/// The drive's first minute as a tape: many blocks, in one closed file.
fn tape() -> &'static [u8] {
    static TAPE: OnceLock<Vec<u8>> = OnceLock::new();
    TAPE.get_or_init(|| {
        let dir = scratch("remote_tape");
        let path = dir.join("drive.wwt");
        let drive = example_drive::Drive::full().length(Minutes::new(1));
        example_drive::first_tape::write(&path, &drive).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(bytes.len() as u64 > 5 * BLOCK, "{} bytes", bytes.len());
        bytes
    })
}

/// Requests of one block, `in_flight` at once, made again at once after a failure.
fn options(in_flight: usize) -> RemoteOptions {
    RemoteOptions {
        in_flight_max: NonZeroUsize::new(in_flight).unwrap(),
        request_len_max: BLOCK_LEN,
        retry_after: Duration::ZERO,
        ..RemoteOptions::default()
    }
}

fn open(home: &Home, dir: &Path, options: RemoteOptions) -> RemoteFolder {
    let cache = BlockCache::open(dir, ROOMY).unwrap();
    RemoteFolder::open(home.clone(), &cache, options).unwrap()
}

/// The whole of `file` as it shows itself.
fn read_all(file: &RemoteFile) -> Result<Vec<u8>, RemoteError> {
    let mut out = vec![0; file.size()? as usize];
    file.read_at(0, &mut out)?;
    Ok(out)
}

/// The bytes of block `block` of `file`.
fn read_block(file: &RemoteFile, block: u64) -> Result<Vec<u8>, RemoteError> {
    let range = block_range(block, file.size()?);
    let mut out = vec![0; (range.end - range.start) as usize];
    file.read_at(range.start, &mut out)?;
    Ok(out)
}

/// Where `block` lies in a file of `len` bytes.
fn block_range(block: u64, len: u64) -> std::ops::Range<u64> {
    block * BLOCK..len.min((block + 1) * BLOCK)
}

/// `got` is `want`, told by the first byte that differs.
#[track_caller]
fn same(got: &[u8], want: &[u8], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let differs = got.iter().zip(want).position(|(a, b)| a != b);
    assert_eq!(differs, None, "{what}: the first byte that differs");
}

/// Remove a test's scratch folder. A folder still open keeps its list of files on a thread of its own, so the
/// directory is taken from under its name first: nothing is created in it while it is removed.
fn remove(dir: &Path) {
    let gone = dir.with_extension("gone");
    std::fs::rename(dir, &gone).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();
}

/// The folders of the cache's files.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    all.filter(|p| p.is_dir()).collect()
}

/// Wait until the lock `name` of every file of the cache is free. A thread that fetched the last block holds a file
/// open a moment longer than its reader.
fn wait_free(dir: &Path, name: &str) {
    for entry in entries(dir) {
        let lock = std::fs::File::open(entry.join(name)).unwrap();
        lock.lock().unwrap();
    }
}

/// Wait until nobody has a file of the cache open.
fn wait_closed(dir: &Path) {
    wait_free(dir, "open.lock");
}
