//! Files that grow at the home, are closed, replaced or removed while they are read here.

use ww_tape::ByteSource;
use ww_tape_remote::{FileStatus, Reading, RemoteError, RemoteFile, Standing, TransportError};

use super::home::{Fault, Home};
use super::reads::same_tape;
use super::{
    BLOCK, LONG, WAIT, entries, noise, open, options, read_all, read_block, same, scratch, small,
    tape,
};

/// The status of `file` once it is no longer `seen`.
fn next(file: &RemoteFile, seen: &FileStatus) -> FileStatus {
    let status = file.wait_status(seen, LONG);
    assert_ne!(status, *seen, "nothing changed");
    status
}

/// A longer file at the home shows its new length only once the new bytes are here, and only those are fetched.
#[test]
fn a_growth_is_shown_once_its_bytes_are_here() {
    let bytes = small(40);
    let (from, to) = (BLOCK + 500, 3 * BLOCK + 9);
    let dir = scratch("remote_growth");
    let home = Home::default();
    home.show("a", 1, &bytes, from as usize, false);
    let folder = open(&home, &dir, options(4));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes[..from as usize], "before");
    let seen = file.status();
    let asked = home.asked().len();

    home.shut();
    home.show("a", 1, &bytes, to as usize, false);
    home.wait_asked(asked + 3);
    assert_eq!(file.status(), seen, "the bytes are still on their way");
    assert!(matches!(
        file.read_at(from, &mut [0]),
        Err(RemoteError::PastEnd { .. })
    ));
    home.open_gate();
    let status = next(&file, &seen);
    assert_eq!((status.len, status.closed), (to, false));

    // the transport is of no use any more, and the new bytes read at once
    home.shut();
    let present = file.reading(Reading::Present(folder.view()));
    same(&read_all(&present).unwrap(), &bytes[..to as usize], "after");
    let mut new = home.asked().split_off(asked);
    new.sort_by_key(|r| r.start);
    assert_eq!(new, [from..2 * BLOCK, 2 * BLOCK..3 * BLOCK, 3 * BLOCK..to]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A close with no new bytes is shown and fetches nothing.
#[test]
fn a_close_alone_is_shown() {
    let bytes = small(41);
    let dir = scratch("remote_close");
    let home = Home::default();
    home.show("a", 1, &bytes, bytes.len(), false);
    let folder = open(&home, &dir, options(1));
    let file = folder.file("a", WAIT).unwrap();
    let seen = file.status();
    assert!(!seen.closed);
    home.put("a", 1, &bytes);
    let status = next(&file, &seen);
    assert_eq!((status.len, status.closed), (seen.len, true));
    assert!(home.asked().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A growth of more blocks than are asked for at once is shown as one.
#[test]
fn a_long_growth_is_shown_as_one() {
    let bytes = noise(42, 70 * BLOCK + 3);
    let dir = scratch("remote_long_growth");
    let home = Home::default();
    home.show("a", 1, &bytes, 0, false);
    let folder = open(&home, &dir, options(4));
    let file = folder.file("a", WAIT).unwrap();
    let seen = file.status();
    home.put("a", 1, &bytes);
    let status = next(&file, &seen);
    assert_eq!((status.len, status.closed), (bytes.len() as u64, true));
    home.shut();
    let present = file.reading(Reading::Present(folder.view()));
    same(&read_all(&present).unwrap(), &bytes, "all of it");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A tape that grows reads as the file at every length shown, through failures at each of them, up to its close.
#[test]
fn a_growing_tape_is_the_file_at_every_length() {
    let bytes = tape();
    let dir = scratch("remote_growing_tape");
    let home = Home::default();
    let step = bytes.len() / 7;
    home.show("drive", 1, bytes, step, false);
    let folder = open(&home, &dir, options(3));
    let file = folder.file("drive", WAIT).unwrap();
    let mut seen = file.status();
    for k in 1..=7 {
        same(
            &read_all(&file).unwrap(),
            &bytes[..seen.len as usize],
            "a length",
        );
        same_tape_so_far(&file, &bytes[..seen.len as usize]);
        if k == 7 {
            break;
        }
        home.fail(seen.len, Fault::Link, 1);
        if k == 6 {
            home.put("drive", 1, bytes);
        } else {
            home.show("drive", 1, bytes, step * (k + 1), false);
        }
        seen = next(&file, &seen);
    }
    assert!(seen.closed);
    same_tape(file, bytes);
    assert_eq!(folder.stats().fetched.get(), bytes.len() as u64);
    std::fs::remove_dir_all(dir).unwrap();
}

/// An unclosed tape reads as the bytes so far do.
fn same_tape_so_far(file: &RemoteFile, bytes: &[u8]) {
    let got = ww_tape::TapeReader::open(file.clone()).unwrap();
    let want = ww_tape::TapeReader::open(bytes).unwrap();
    assert_eq!(got.pieces(), want.pieces());
    for piece in 0..want.pieces().len() {
        assert_eq!(got.entries(piece).unwrap(), want.entries(piece).unwrap());
    }
}

/// A growth while the home is not reached comes by itself once it is.
#[test]
fn a_growth_missed_while_the_link_was_down_comes() {
    let bytes = small(43);
    let dir = scratch("remote_missed");
    let home = Home::default();
    home.show("a", 1, &bytes, 10, false);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    let seen = file.status();
    home.set_down(true);
    home.put("a", 1, &bytes);
    assert_eq!(file.status(), seen);
    home.set_down(false);
    assert!(next(&file, &seen).closed);
    same(
        &read_all(&file).unwrap(),
        &bytes,
        "after the link came back",
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// A home that says a file is shorter than it was is not believed: a byte once final stays.
#[test]
fn a_file_never_gets_shorter() {
    let bytes = small(44);
    let dir = scratch("remote_shorter");
    let home = Home::of("a", &bytes);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes, "before");
    let (seen, status) = (folder.listing().mark, file.status());
    home.show("a", 1, &bytes, 5, false);
    folder.wait_listing(seen, LONG);
    assert_eq!(file.status(), status);
    same(&read_all(&file).unwrap(), &bytes, "after");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A replaced file is another one: the old one reads on as far as it is here and never gives a new byte, and the name
/// opened again gives the new one.
#[test]
fn a_replaced_file_stays_what_it_was() {
    let (old, new) = (small(45), small(46));
    let dir = scratch("remote_replaced");
    let home = Home::of("a", &old);
    let folder = open(&home, &dir, options(1));
    let file = folder.file("a", WAIT).unwrap();
    let block =
        |bytes: &[u8], b: u64| bytes[(b * BLOCK) as usize..((b + 1) * BLOCK) as usize].to_vec();
    same(&read_block(&file, 1).unwrap(), &block(&old, 1), "before");
    let seen = file.status();
    home.put("a", 2, &new);
    let status = next(&file, &seen);
    assert_eq!(status.standing, Standing::Replaced);
    assert_eq!(status.len, old.len() as u64);

    let again = folder.file("a", WAIT).unwrap();
    assert_ne!(again.generation(), file.generation());
    assert_eq!(again.status().standing, Standing::Current);
    same(&read_all(&again).unwrap(), &new, "the new one");
    same(
        &read_block(&file, 1).unwrap(),
        &block(&old, 1),
        "the old one",
    );
    let gone = read_block(&file, 2);
    assert!(
        matches!(gone, Err(RemoteError::Transport(TransportError::Gone))),
        "{gone:?}"
    );
    same(&read_block(&file, 1).unwrap(), &block(&old, 1), "still");
    assert_eq!(entries(&dir).len(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A file removed at the home reads on as far as it is here.
#[test]
fn a_removed_file_reads_on() {
    let bytes = small(47);
    let dir = scratch("remote_removed");
    let home = Home::of("a", &bytes);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes, "before");
    let seen = file.status();
    home.remove("a");
    assert_eq!(next(&file, &seen).standing, Standing::Removed);
    same(&read_all(&file).unwrap(), &bytes, "after");
    assert!(matches!(
        folder.file("a", WAIT).map(drop),
        Err(RemoteError::NotListed(_))
    ));
    std::fs::remove_dir_all(dir).unwrap();
}
