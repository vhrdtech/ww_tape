//! A crash while a block is kept: the bytes and their record reach the disk in any order, whole, in part or not at all.

use std::path::Path;

use super::home::Home;
use super::{
    BLOCK, WAIT, entries, open, options, read_all, read_block, same, scratch, small, wait_closed,
};

/// The two files of an entry.
#[derive(Clone)]
struct Files {
    blocks: Vec<u8>,
    hashes: Vec<u8>,
}

impl Files {
    fn read(entry: &Path) -> Self {
        Self {
            blocks: std::fs::read(entry.join("blocks")).unwrap(),
            hashes: std::fs::read(entry.join("hashes")).unwrap(),
        }
    }

    fn write(&self, entry: &Path) {
        std::fs::write(entry.join("blocks"), &self.blocks).unwrap();
        std::fs::write(entry.join("hashes"), &self.hashes).unwrap();
    }
}

/// What a crash between `before` and `after` may leave of a file: either one, `after` up to the middle of what
/// changed, and `after`'s length with zeros for what changed.
fn torn(before: &[u8], after: &[u8]) -> [Vec<u8>; 4] {
    let old = |k: usize| before.get(k).copied();
    let changed: Vec<usize> = (0..after.len())
        .filter(|&k| old(k) != Some(after[k]))
        .collect();
    let (first, last) = (changed[0], changed[changed.len() - 1]);
    let middle = first + (last - first) / 2;
    let mut half = after[..middle].to_vec();
    half.extend(before.iter().skip(middle));
    let mut zeros = after.to_vec();
    changed.iter().for_each(|&k| zeros[k] = 0);
    [before.to_vec(), after.to_vec(), half, zeros]
}

/// Every state a crash may leave between `before` and `after` reads as `bytes`.
fn every_crash_reads(dir: &Path, home: &Home, before: &Files, after: &Files, bytes: &[u8]) {
    let entry = &entries(dir)[0];
    for (b, blocks) in torn(&before.blocks, &after.blocks).iter().enumerate() {
        for (h, hashes) in torn(&before.hashes, &after.hashes).iter().enumerate() {
            let files = Files {
                blocks: blocks.clone(),
                hashes: hashes.clone(),
            };
            files.write(entry);
            let folder = open(home, dir, options(2));
            let file = folder.file("a", WAIT).unwrap();
            let what = format!("blocks {b}, hashes {h}");
            same(&read_all(&file).unwrap(), bytes, &what);
            same(&read_all(&file).unwrap(), bytes, &what);
            drop((file, folder));
            wait_closed(dir);
        }
    }
}

/// Fetch the first `blocks` blocks into the cache of `dir` and close it: its files.
fn keep_first(home: &Home, dir: &Path, blocks: u64) -> Files {
    let folder = open(home, dir, options(1));
    let file = folder.file("a", WAIT).unwrap();
    for block in 0..blocks {
        read_block(&file, block).unwrap();
    }
    drop((file, folder));
    wait_closed(dir);
    Files::read(&entries(dir)[0])
}

/// The crash falls on each block in turn.
#[test]
fn a_crash_while_any_block_is_kept_never_gives_a_wrong_byte() {
    let bytes = small(30);
    for block in 0..(bytes.len() as u64).div_ceil(BLOCK) {
        let dir = scratch("remote_crash");
        let home = Home::of("a", &bytes);
        let before = keep_first(&home, &dir, block);
        let after = keep_first(&home, &dir, block + 1);
        every_crash_reads(&dir, &home, &before, &after, &bytes);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The crash falls on a block that grows: its first bytes were kept before, with a record of their own.
#[test]
fn a_crash_while_a_block_grows_never_gives_a_wrong_byte() {
    let bytes = small(31);
    let part = 2 * BLOCK + 777;
    for grown in [part + 1, 3 * BLOCK - 1, 3 * BLOCK] {
        let dir = scratch("remote_crash_grow");
        let home = Home::default();
        home.show("a", 1, &bytes, part as usize, false);
        let before = keep_first(&home, &dir, 3);
        home.show("a", 1, &bytes, grown as usize, false);
        let after = keep_first(&home, &dir, 3);
        assert_eq!(
            home.asked().last(),
            Some(&(part..grown)),
            "only the new bytes"
        );
        every_crash_reads(&dir, &home, &before, &after, &bytes[..grown as usize]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
