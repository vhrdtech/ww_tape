//! The cache on disk: read again without the home, damaged at every block, and shared by two windows.

use std::fs::File;
use std::path::Path;

use ww_tape::ByteSource;
use ww_tape_fs::positional::{read_file_at, write_file_at};

use super::home::Home;
use super::{
    BLOCK, WAIT, entries, open, options, read_all, read_block, same, scratch, small, wait_closed,
    wait_free,
};

/// Bytes of the head of `hashes` and of each record after it.
const HEADER: u64 = 48;
const RECORD: u64 = 36;

/// Read the file `a` of `home` through the cache in `dir` and close it: the bytes the transport brought for it.
fn read_and_close(home: &Home, dir: &Path, bytes: &[u8], what: &str) -> u64 {
    let folder = open(home, dir, options(4));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), bytes, what);
    // and once more, now that every block was looked at
    same(&read_all(&file).unwrap(), bytes, what);
    let fetched = folder.stats().fetched.get();
    drop((file, folder));
    wait_closed(dir);
    fetched
}

/// What is done to a closed cache at one block.
#[derive(Copy, Clone, Debug)]
enum Damage {
    /// The block's bytes are zeros.
    Zeros,
    /// The bytes end in the block, and a hole follows up to the old length.
    Hole,
    /// The bytes end in the block.
    Cut,
    /// One bit of the block differs.
    Flip,
    /// The block's bytes are those of another block, which its own record vouches for elsewhere.
    Moved,
    RecordZeros,
    RecordFlip,
    /// The records end in the block's.
    RecordsCut,
    /// The head of the records is gone.
    Header,
}

fn damage(entry: &Path, block: u64, len: u64, damage: Damage) {
    let open = |name| {
        let mut options = File::options();
        options.read(true).write(true);
        options.open(entry.join(name)).unwrap()
    };
    let (blocks, hashes) = (open("blocks"), open("hashes"));
    let start = block * BLOCK;
    let here = (len - start).min(BLOCK);
    let record = HEADER + RECORD * block;
    let flip = |file: &File, at: u64| {
        let mut byte = [0];
        read_file_at(file, at, &mut byte).unwrap();
        write_file_at(file, at, &[byte[0] ^ 0x10]).unwrap();
    };
    match damage {
        Damage::Zeros => write_file_at(&blocks, start, &vec![0; here as usize]).unwrap(),
        Damage::Hole => {
            blocks.set_len(start + 10).unwrap();
            blocks.set_len(len).unwrap();
        }
        Damage::Cut => blocks.set_len(start + 10).unwrap(),
        Damage::Flip => flip(&blocks, start + here / 2),
        Damage::Moved => {
            let mut other = vec![0; here as usize];
            let from = if block == 0 { BLOCK } else { 0 };
            read_file_at(&blocks, from, &mut other).unwrap();
            write_file_at(&blocks, start, &other).unwrap();
        }
        Damage::RecordZeros => write_file_at(&hashes, record, &[0; RECORD as usize]).unwrap(),
        Damage::RecordFlip => flip(&hashes, record + 7),
        Damage::RecordsCut => hashes.set_len(record + 10).unwrap(),
        Damage::Header => flip(&hashes, 3),
    }
}

/// Whatever happens to the cache at any block, the file reads as it is. What was lost is fetched again, no more, and
/// the cache is whole after it.
#[test]
fn damage_at_any_block_is_fetched_again() {
    let bytes = small(20);
    let len = bytes.len() as u64;
    let dir = scratch("remote_damage");
    let home = Home::of("a", &bytes);
    assert_eq!(read_and_close(&home, &dir, &bytes, "first"), len);
    assert_eq!(read_and_close(&home, &dir, &bytes, "again"), 0, "all kept");
    for block in 0..len.div_ceil(BLOCK) {
        let one = (len - block * BLOCK).min(BLOCK);
        let rest = len - block * BLOCK;
        for (kind, lost) in [
            (Damage::Zeros, one),
            (Damage::Hole, rest),
            (Damage::Cut, rest),
            (Damage::Flip, one),
            (Damage::Moved, one),
            (Damage::RecordZeros, one),
            (Damage::RecordFlip, one),
            (Damage::RecordsCut, rest),
            (Damage::Header, len),
        ] {
            let what = format!("{kind:?} at block {block}");
            damage(&entries(&dir)[0], block, len, kind);
            assert_eq!(read_and_close(&home, &dir, &bytes, &what), lost, "{what}");
            assert_eq!(read_and_close(&home, &dir, &bytes, &what), 0, "{what}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A cache cut at any block while the file is open and every block was checked: a block past the cut is fetched
/// again, and none reads as the hole that the blocks kept after the cut leave.
#[test]
fn a_cut_while_open_never_reads_as_zeros() {
    let bytes = small(21);
    for block in 0..(bytes.len() as u64).div_ceil(BLOCK) {
        let dir = scratch("remote_cut_open");
        let folder = open(&Home::of("a", &bytes), &dir, options(3));
        let file = folder.file("a", WAIT).unwrap();
        same(&read_all(&file).unwrap(), &bytes, "before the cut");
        let blocks = File::options()
            .write(true)
            .open(entries(&dir)[0].join("blocks"))
            .unwrap();
        blocks.set_len(block * BLOCK + 10).unwrap();
        for k in 0..3 {
            let what = format!("cut at block {block}, read {k}");
            same(&read_all(&file).unwrap(), &bytes, &what);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Two windows of one program read the same blocks: the second fetches nothing.
#[test]
fn a_second_window_reads_what_is_here() {
    let bytes = small(22);
    let dir = scratch("remote_windows");
    let folder = open(&Home::of("a", &bytes), &dir, options(3));
    let first = folder.file("a", WAIT).unwrap();
    same(&read_all(&first).unwrap(), &bytes, "the first");
    let second = folder.file("a", WAIT).unwrap();
    same(&read_all(&second).unwrap(), &bytes, "the second");
    assert_eq!(folder.stats().fetched.get(), bytes.len() as u64);
    drop(first);
    same(&read_all(&second).unwrap(), &bytes, "the second alone");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two programs with one cache, as two folders opened on it are: the second reads what the first kept, keeps nothing
/// while the first has the file, and keeps blocks once it is gone.
#[test]
fn a_second_program_keeps_nothing_until_the_first_is_gone() {
    let bytes = small(23);
    let dir = scratch("remote_programs");
    let home = Home::of("a", &bytes);
    let cache = ww_tape_remote::BlockCache::open(&dir, super::ROOMY).unwrap();
    let first = open(&home, &dir, options(1));
    let one = first.file("a", WAIT).unwrap();
    let second = open(&home, &dir, options(1));
    let two = second.file("a", WAIT).unwrap();
    let want = |b: u64| &bytes[(b * BLOCK) as usize..((b + 1) * BLOCK) as usize];

    same(&read_block(&one, 0).unwrap(), want(0), "kept by the first");
    same(&read_block(&two, 0).unwrap(), want(0), "read by the second");
    assert_eq!(second.stats().fetched.get(), 0);
    same(
        &read_block(&two, 1).unwrap(),
        want(1),
        "fetched by the second",
    );
    assert_eq!(second.stats().not_kept, 1);
    assert_eq!(cache.usage().unwrap().kept.get(), BLOCK);
    // kept by the first after the second looked for it in vain
    same(&read_block(&one, 2).unwrap(), want(2), "kept by the first");
    same(&read_block(&two, 2).unwrap(), want(2), "read by the second");
    assert_eq!(second.stats().fetched.get(), BLOCK);

    drop((one, first));
    wait_free(&dir, "write.lock");
    same(&read_block(&two, 3).unwrap(), want(3), "kept by the second");
    assert_eq!(second.stats().not_kept, 1);
    assert_eq!(cache.usage().unwrap().kept.get(), 3 * BLOCK);
    same(&read_all(&two).unwrap(), &bytes, "the whole");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A program that doesn't keep the blocks checks them at each read: a hole made after it first read them, and covered
/// again by the one that keeps them, is no zeros to it.
#[test]
fn a_second_program_never_reads_a_hole_as_zeros() {
    let bytes = small(24);
    let len = bytes.len() as u64;
    let dir = scratch("remote_programs_hole");
    let home = Home::of("a", &bytes);
    let first = open(&home, &dir, options(1));
    let one = first.file("a", WAIT).unwrap();
    same(&read_all(&one).unwrap(), &bytes, "the first");
    let second = open(&home, &dir, options(1));
    let two = second.file("a", WAIT).unwrap();
    same(&read_all(&two).unwrap(), &bytes, "the second");
    damage(&entries(&dir)[0], 1, len, Damage::Hole);
    same(&read_all(&two).unwrap(), &bytes, "over a hole");
    assert_eq!(second.stats().fetched.get(), len - BLOCK);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same name in another scope, and another file of the same bytes' length, never share a block.
#[test]
fn scopes_and_names_have_places_of_their_own() {
    let (bytes, other) = (small(25), small(26));
    let dir = scratch("remote_scopes");
    let (one, two) = (Home::of("a", &bytes), Home::of("a", &other));
    one.put("b", 1, &other);
    let scoped = |home: &Home, scope: &str| {
        let options = ww_tape_remote::RemoteOptions {
            scope: scope.to_owned(),
            ..options(2)
        };
        open(home, &dir, options)
    };
    let (first, second) = (scoped(&one, "one"), scoped(&two, "two"));
    for _ in 0..2 {
        let read = |folder: &ww_tape_remote::RemoteFolder, name| {
            read_all(&folder.file(name, WAIT).unwrap()).unwrap()
        };
        same(&read(&first, "a"), &bytes, "one's a");
        same(&read(&first, "b"), &other, "one's b");
        same(&read(&second, "a"), &other, "two's a");
    }
    assert_eq!(entries(&dir).len(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

/// An empty file has nothing to fetch.
#[test]
fn an_empty_file_reads() {
    let dir = scratch("remote_empty");
    let home = Home::of("a", &[]);
    let folder = open(&home, &dir, options(1));
    let file = folder.file("a", WAIT).unwrap();
    assert_eq!(file.size().unwrap(), 0);
    file.read_at(0, &mut []).unwrap();
    assert!(home.asked().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}
