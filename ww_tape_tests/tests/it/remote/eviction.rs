//! The cache under its limit.

use std::path::Path;

use exact_units::Bytes;
use ww_tape_remote::{BlockCache, RemoteFolder, Standing};

use super::home::Home;
use super::{BLOCK, LONG, WAIT, noise, options, read_all, same, scratch, wait_closed};

/// A home with the files `names`, two blocks each, and a cache of `limit` blocks in `dir`.
fn start(dir: &Path, names: &[&str], limit: u64) -> (Home, BlockCache, RemoteFolder) {
    let home = Home::default();
    for name in names {
        home.put(name, 1, &bytes_of(name));
    }
    let cache = BlockCache::open(dir, Bytes::new(limit * BLOCK)).unwrap();
    let folder = RemoteFolder::open(home.clone(), &cache, options(1)).unwrap();
    (home, cache, folder)
}

fn bytes_of(name: &str) -> Vec<u8> {
    noise(name.as_bytes()[0], 2 * BLOCK)
}

/// Read the whole file `name`, close it, and give the bytes fetched for it.
fn read_and_close(folder: &RemoteFolder, dir: &Path, name: &str) -> u64 {
    let before = folder.stats().fetched.get();
    let file = folder.file(name, WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes_of(name), name);
    drop(file);
    wait_closed(dir);
    folder.stats().fetched.get() - before
}

/// The file used longest ago goes, not the one kept longest ago.
#[test]
fn the_file_used_longest_ago_goes_first() {
    let dir = scratch("remote_oldest");
    let (_, cache, folder) = start(&dir, &["a", "b", "c"], 4);
    let read = |name| read_and_close(&folder, &dir, name);
    assert_eq!(read("a"), 2 * BLOCK);
    assert_eq!(read("b"), 2 * BLOCK);
    assert_eq!(read("a"), 0, "kept");
    assert_eq!(read("c"), 2 * BLOCK, "in the place of b");
    assert_eq!(cache.usage().unwrap().files, 2);
    assert_eq!(read("a"), 0, "still kept");
    assert_eq!(read("c"), 0, "kept");
    assert_eq!(read("b"), 2 * BLOCK, "evicted before");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The blocks kept stay under the limit after every read, whatever the order, and every read is right.
#[test]
fn the_folder_stays_under_its_limit() {
    let dir = scratch("remote_limit");
    let names = ["a", "b", "c", "d", "e"];
    let (_, cache, folder) = start(&dir, &names, 5);
    for k in 0..25_usize {
        read_and_close(&folder, &dir, names[k * k % 5]);
        let kept = cache.usage().unwrap().kept.get();
        assert!(kept <= 5 * BLOCK, "{kept} bytes after read {k}");
        assert!(kept >= 2 * BLOCK, "the file just read is kept");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// An open file is never evicted. With no room left a block is not kept, and reads all the same.
#[test]
fn an_open_file_is_never_evicted() {
    let dir = scratch("remote_open_kept");
    let (_, cache, folder) = start(&dir, &["a", "b"], 2);
    let open = folder.file("a", WAIT).unwrap();
    same(&read_all(&open).unwrap(), &bytes_of("a"), "a");
    let other = folder.file("b", WAIT).unwrap();
    for _ in 0..2 {
        same(&read_all(&other).unwrap(), &bytes_of("b"), "b");
        same(&read_all(&open).unwrap(), &bytes_of("a"), "a");
    }
    let stats = folder.stats();
    assert_eq!(stats.not_kept, 2);
    assert_eq!(stats.fetched.get(), 4 * BLOCK, "b's blocks stay in memory");
    assert_eq!(cache.usage().unwrap().kept.get(), 2 * BLOCK);

    // a closed file makes room again
    drop((open, other));
    wait_closed(&dir);
    assert_eq!(read_and_close(&folder, &dir, "b"), 2 * BLOCK);
    assert_eq!(
        read_and_close(&folder, &dir, "b"),
        0,
        "kept in the place of a"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// The bytes of a replaced file go before those of any file still at the home.
#[test]
fn a_replaced_file_goes_first() {
    let dir = scratch("remote_replaced_first");
    let (home, _, folder) = start(&dir, &["a", "b", "c"], 4);
    read_and_close(&folder, &dir, "b");
    let old = folder.file("a", WAIT).unwrap();
    read_all(&old).unwrap();
    let seen = old.status();
    home.put("a", 2, &noise(0, 2 * BLOCK));
    let standing = old.wait_status(&seen, LONG).standing;
    assert_eq!(standing, Standing::Replaced);
    drop(old);
    wait_closed(&dir);
    read_and_close(&folder, &dir, "c");
    assert_eq!(
        read_and_close(&folder, &dir, "b"),
        0,
        "used longer ago than a"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// A cache opened with a smaller limit is brought under it, and a clear leaves only what is open.
#[test]
fn a_smaller_limit_and_a_clear_free_the_disk() {
    let dir = scratch("remote_smaller");
    let (_, _, folder) = start(&dir, &["a", "b", "c"], 6);
    for name in ["a", "b", "c"] {
        read_and_close(&folder, &dir, name);
    }
    let cache = BlockCache::open(&dir, Bytes::new(4 * BLOCK)).unwrap();
    let usage = cache.usage().unwrap();
    assert_eq!((usage.kept.get(), usage.files), (4 * BLOCK, 2));

    let open = folder.file("c", WAIT).unwrap();
    let left = cache.clear().unwrap();
    assert_eq!((left.kept.get(), left.files), (2 * BLOCK, 1));
    let before = folder.stats().fetched.get();
    same(&read_all(&open).unwrap(), &bytes_of("c"), "c");
    assert_eq!(folder.stats().fetched.get(), before, "it was open");
    std::fs::remove_dir_all(dir).unwrap();
}
