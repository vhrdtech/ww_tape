//! A mapped read of a file at the home: its blocks as the cache holds them, filled as they are read.

use exact_units::Bytes;
use ww_tape::index::IndexEntry;
use ww_tape::{PieceTapes, TapeReader};
use ww_tape_fs::FileSource;
use ww_tape_fs::follow::{ChainFiles, ChainWake};
use ww_tape_fs::mapped::{MapError, MappedTape};
use ww_tape_remote::{
    BlockCache, Reading, RemoteChain, RemoteError, RemoteFile, RemoteFolder, RemoteWake, Standing,
};

use super::home::Home;
use super::{
    BLOCK, LONG, ROOMY, WAIT, entries, open, options, read_all, remove, same, scratch, wait_closed,
};
use crate::mapped::{closed_file, entries as entries_of, payload_byte, read_items};

type Tape = MappedTape<RemoteFile>;
type Refused = MapError<RemoteError>;

/// A tape at the home and what it holds.
struct Source {
    bytes: Vec<u8>,
    /// Its chunks and the items of each.
    chunks: Vec<(IndexEntry, Vec<Vec<u8>>)>,
}

fn source(name: &str) -> Source {
    let path = closed_file(name);
    let r = TapeReader::open(FileSource::open(&path).unwrap()).unwrap();
    let chunks = entries_of(&r).into_iter().map(|e| (e, read_items(&r, &e)));
    let chunks: Vec<_> = chunks.collect();
    let bytes = std::fs::read(&path).unwrap();
    drop(r);
    remove(path.parent().unwrap());
    assert!(bytes.len() as u64 > 4 * BLOCK, "{} bytes", bytes.len());
    Source { bytes, chunks }
}

/// Every item of `chunks` reads through `m` as it is.
#[track_caller]
fn same_items(m: &mut Tape, chunks: &[(IndexEntry, Vec<Vec<u8>>)], what: &str) {
    for (e, items) in chunks {
        let c = m.chunk(0, e).unwrap();
        assert_eq!(c.len(), items.len(), "{what}: the chunk at {}", e.offset);
        for (i, item) in items.iter().enumerate() {
            same(
                &c.item(i).unwrap(),
                item,
                &format!("{what}: item {i} of the chunk at {}", e.offset),
            );
        }
        assert!(c.chunk().is_ok(), "{what}: the whole chunk");
    }
    assert_eq!(m.stats().segments_bad, 0, "{what}");
}

fn is_not_here(e: &Refused) -> bool {
    matches!(e.source_error(), Some(RemoteError::NotHere { .. }))
}

/// A wait for whatever comes to `folder`.
fn wake(folder: &RemoteFolder) -> RemoteWake {
    RemoteChain::new(folder, "", PieceTapes::Each, WAIT).wake()
}

/// What `read` gives once all its bytes came, each time it lacks some told as such.
fn once_here<T>(folder: &RemoteFolder, mut read: impl FnMut() -> Result<T, Refused>) -> T {
    // made before the first look, so nothing that comes after it is missed
    let wake = wake(folder);
    loop {
        match read() {
            Ok(got) => return got,
            Err(e) if is_not_here(&e) => wake.wait(LONG),
            Err(e) => panic!("{e}"),
        }
    }
}

/// A read that waits fetches what it lacks, and what it read is then mapped with no further fetch.
#[test]
fn a_waiting_read_fetches_what_it_lacks() {
    let source = source("remote_mapped_wait_source");
    let dir = scratch("remote_mapped_wait");
    let home = Home::of("t", &source.bytes);
    let folder = open(&home, &dir, options(3));
    let file = folder.file("t", WAIT).unwrap();
    let mut m = MappedTape::over(file.clone()).unwrap();
    assert_eq!(m.sealed(), source.bytes.len() as u64);
    let (e, items) = &source.chunks[2];
    same(&m.chunk(0, e).unwrap().item(1).unwrap(), &items[1], "one");
    let part = folder.stats().fetched.get();
    assert!(part < source.bytes.len() as u64, "{part} bytes for one");
    same_items(&mut m, &source.chunks, "all");

    let asked = home.asked().len();
    let mut again = MappedTape::over(file).unwrap();
    same_items(&mut again, &source.chunks, "again");
    assert_eq!(home.asked().len(), asked);
    // an item is a slice of the mapping, not a copy: two reads of it give the same place
    let c = again.chunk(0, e).unwrap();
    assert_eq!(c.item(1).unwrap().as_ptr(), c.item(1).unwrap().as_ptr());
    drop((m, again, c, folder));
    remove(&dir);
}

/// A read that doesn't wait says what is not here. That is never taken for damage: once the bytes came, the same
/// chunk gives every item.
#[test]
fn a_missing_part_is_told_and_never_taken_for_damage() {
    let source = source("remote_mapped_present_source");
    let dir = scratch("remote_mapped_present");
    let home = Home::of("t", &source.bytes);
    let folder = open(&home, &dir, options(2));
    let present = Reading::Present(folder.view());
    let file = folder.file("t", present).unwrap();
    let mut m = once_here(&folder, || MappedTape::over(file.clone()));
    // its head and first segment are in one block, its last items in the next
    let (e, items) = &source.chunks[3];
    let block = |at: u64| at / BLOCK;
    assert_eq!(block(e.offset), block(e.offset + (72 << 10)));
    assert_eq!(block(e.offset) + 1, block(e.offset + u64::from(e.len)));
    let c = once_here(&folder, || m.chunk(0, e));

    home.shut();
    for round in 0..2 {
        let mut missing = 0;
        for (i, item) in items.iter().enumerate() {
            match c.item(i) {
                Ok(got) => same(&got, item, "an item that is here"),
                Err(e) => {
                    assert!(is_not_here(&e), "round {round}, item {i}: {e}");
                    missing += 1;
                }
            }
        }
        assert!(missing > 0, "round {round}: the chunk spans two blocks");
        assert_eq!(m.stats().segments_bad, 0, "round {round}");
    }
    home.open_gate();
    for (i, item) in items.iter().enumerate() {
        same(&once_here(&folder, || c.item(i)), item, "once here");
    }
    once_here(&folder, || c.chunk().map(drop));
    for (e, items) in &source.chunks {
        let c = once_here(&folder, || m.chunk(0, e));
        for (i, item) in items.iter().enumerate() {
            same(&once_here(&folder, || c.item(i)), item, "all");
        }
    }
    assert_eq!(m.stats().segments_bad, 0);
    drop((m, c, file, folder));
    remove(&dir);
}

/// Damage at the home is still found, by its segment.
#[test]
fn a_damaged_segment_is_refused() {
    let mut source = source("remote_mapped_damaged_source");
    let path = closed_file("remote_mapped_damaged_place");
    let r = TapeReader::open(FileSource::open(&path).unwrap()).unwrap();
    let flip = payload_byte(&r, &source.chunks[0].0, (1 << 16) + 100);
    drop(r);
    remove(path.parent().unwrap());
    source.bytes[flip as usize] ^= 0x40;
    let dir = scratch("remote_mapped_damaged");
    let home = Home::of("t", &source.bytes);
    let folder = open(&home, &dir, options(2));
    let mut m = MappedTape::over(folder.file("t", WAIT).unwrap()).unwrap();
    let (e, items) = &source.chunks[0];
    let c = m.chunk(0, e).unwrap();
    let mut refused = 0;
    for (i, item) in items.iter().enumerate() {
        match c.item(i) {
            Ok(got) => same(&got, item, "an item beside the damage"),
            Err(MapError::Segment { segment, .. }) => {
                assert_eq!(segment, 1);
                refused += 1;
            }
            Err(e) => panic!("item {i}: {e}"),
        }
    }
    assert!(refused > 0);
    assert_eq!(m.stats().segments_bad, 1, "checked once");
    drop((m, c, folder));
    remove(&dir);
}

/// A cache with room for one block: what it doesn't keep is copied from memory, and reads the same.
#[test]
fn a_cache_with_no_room_still_reads() {
    let source = source("remote_mapped_full_source");
    let dir = scratch("remote_mapped_full");
    let home = Home::of("t", &source.bytes);
    let cache = BlockCache::open(&dir, Bytes::new(BLOCK)).unwrap();
    let folder = RemoteFolder::open(home, &cache, options(2)).unwrap();
    let mut m = MappedTape::over(folder.file("t", WAIT).unwrap()).unwrap();
    same_items(&mut m, &source.chunks, "with no room");
    assert!(folder.stats().not_kept > 0);
    assert!(cache.usage().unwrap().kept.get() <= BLOCK);
    drop((m, folder));
    remove(&dir);
}

/// A file that grows: a refresh finds the new chunks, and an item read before stays.
#[test]
fn a_refresh_finds_what_the_home_wrote_since() {
    let source = source("remote_mapped_growth_source");
    let last = source.chunks[1].0;
    let from = last.offset + u64::from(last.len);
    let dir = scratch("remote_mapped_growth");
    let home = Home::default();
    home.show("t", 1, &source.bytes, from as usize, false);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("t", WAIT).unwrap();
    let mut m = MappedTape::over(file.clone()).unwrap();
    assert_eq!(m.sealed(), from);
    same_items(&mut m, &source.chunks[..2], "before");
    let early = m.chunk(0, &last).unwrap().item(4).unwrap();
    assert!(!m.refresh().unwrap(), "nothing new");
    let new = &source.chunks[5].0;
    assert!(matches!(
        m.chunk_at(new.offset),
        Err(MapError::Unsealed { .. })
    ));

    let seen = file.status();
    home.put("t", 1, &source.bytes);
    assert_eq!(
        file.wait_status(&seen, LONG).len,
        source.bytes.len() as u64,
        "the new length, with its bytes here"
    );
    assert!(m.refresh().unwrap());
    assert_eq!(m.sealed(), source.bytes.len() as u64);
    same_items(&mut m, &source.chunks, "after");
    same(&early, &source.chunks[1].1[4], "the early item");
    drop((m, early, file, folder));
    remove(&dir);
}

/// Other bytes under the name: a refresh refuses the tape, what it handed out stays, and the name opened again reads.
#[test]
fn a_replaced_file_is_refused_by_a_refresh() {
    let source = source("remote_mapped_replaced_source");
    let dir = scratch("remote_mapped_replaced");
    let home = Home::of("t", &source.bytes);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("t", WAIT).unwrap();
    let mut m = MappedTape::over(file.clone()).unwrap();
    let (e, items) = &source.chunks[2];
    let item = m.chunk(0, e).unwrap().item(1).unwrap();
    let seen = file.status();
    home.put("t", 2, &source.bytes);
    assert_eq!(file.wait_status(&seen, LONG).standing, Standing::Replaced);
    assert!(matches!(m.refresh(), Err(MapError::Replaced { .. })));
    assert!(matches!(m.chunk(0, e), Err(MapError::Refused { .. })));
    same(&item, &items[1], "what was handed out");
    let mut new = MappedTape::over(folder.file("t", WAIT).unwrap()).unwrap();
    same_items(&mut new, &source.chunks, "the new file");
    drop((m, new, item, file, folder));
    remove(&dir);
}

/// An item keeps its file in the cache: nothing evicts it before the last hold is gone.
#[test]
fn an_item_held_keeps_its_file_in_the_cache() {
    let source = source("remote_mapped_held_source");
    let dir = scratch("remote_mapped_held");
    let home = Home::of("t", &source.bytes);
    let cache = BlockCache::open(&dir, ROOMY).unwrap();
    let folder = RemoteFolder::open(home, &cache, options(2)).unwrap();
    let mut m = MappedTape::over(folder.file("t", WAIT).unwrap()).unwrap();
    let (e, items) = &source.chunks[2];
    let item = m.chunk(0, e).unwrap().item(1).unwrap();
    drop((m, folder));
    assert_eq!(cache.clear().unwrap().files, 1, "the file is in use");
    same(&item, &items[1], "after the clear");
    drop(item);
    wait_closed(&dir);
    assert_eq!(cache.clear().unwrap().files, 0);
    remove(&dir);
}

/// The cache's file cut at any block after all of it was read: a mapping made then never takes the hole for bytes.
#[test]
fn a_file_cut_before_it_is_mapped_is_fetched_again() {
    let source = source("remote_mapped_cut_source");
    let len = source.bytes.len() as u64;
    for block in 0..len / BLOCK {
        let dir = scratch("remote_mapped_cut");
        let home = Home::of("t", &source.bytes);
        let folder = open(&home, &dir, options(2));
        let file = folder.file("t", WAIT).unwrap();
        same(&read_all(&file).unwrap(), &source.bytes, "before");
        cut(&entries(&dir)[0], block * BLOCK);
        let mut m = MappedTape::over(file).unwrap();
        same_items(&mut m, &source.chunks, &format!("cut at block {block}"));
        drop((m, folder));
        remove(&dir);
    }
}

/// Cut the blocks of the cache's file in `entry` to `len` bytes.
fn cut(entry: &std::path::Path, len: u64) {
    let blocks = std::fs::OpenOptions::new()
        .write(true)
        .open(entry.join("blocks"))
        .unwrap();
    blocks.set_len(len).unwrap();
}

/// A second program with the same cache maps what the first keeps. It never makes a file longer that was cut: the
/// first would take the hole for its blocks.
#[test]
fn a_second_program_maps_what_the_first_keeps() {
    let source = source("remote_mapped_second_source");
    let dir = scratch("remote_mapped_second");
    let home = Home::of("t", &source.bytes);
    let first = open(&home, &dir, options(2));
    let keeper = first.file("t", WAIT).unwrap();
    same(&read_all(&keeper).unwrap(), &source.bytes, "the first");
    let asked = home.asked().len();
    let second = open(&home, &dir, options(2));
    let file = second.file("t", WAIT).unwrap();
    let mut m = MappedTape::over(file.clone()).unwrap();
    same_items(&mut m, &source.chunks, "the second");
    assert_eq!(home.asked().len(), asked, "all of it was here");
    drop(m);

    cut(&entries(&dir)[0], 2 * BLOCK);
    let refused = MappedTape::over(file).map(drop);
    assert!(
        matches!(refused, Err(MapError::Fs(RemoteError::Cache(_)))),
        "{refused:?}"
    );
    same(&read_all(&keeper).unwrap(), &source.bytes, "the first");
    drop((keeper, first, second));
    remove(&dir);
}
