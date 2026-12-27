//! Folders opened while the home is not reached, from what the cache kept.

use std::path::Path;
use std::time::Duration;

use ww_tape::ByteSource;
use ww_tape_remote::{Reading, RemoteError, Standing, TransportError};

use super::home::Home;
use super::reads::same_tape;
use super::{
    BLOCK, LONG, WAIT, open, options, read_all, read_block, remove, same, scratch, small, tape,
};

/// Read the whole file `name` of `home` through the cache in `dir`, then close everything.
fn look_at(home: &Home, dir: &Path, name: &str, bytes: &[u8]) {
    let folder = open(home, dir, options(3));
    let file = folder.file(name, WAIT).unwrap();
    same(&read_all(&file).unwrap(), bytes, name);
}

/// What was read before reads with the home down from the start, a tape opened from its end included. What was not
/// says that it is late, and comes once the home is back.
#[test]
fn what_was_read_before_opens_without_the_home() {
    let (bytes, other) = (tape(), small(60));
    let dir = scratch("remote_offline");
    let home = Home::of("drive", bytes);
    home.put("b", 1, &other);
    look_at(&home, &dir, "drive", bytes);

    home.set_down(true);
    let folder = open(&home, &dir, options(2));
    assert!(matches!(folder.link_error(), Some(TransportError::Link(_))));
    let kept = folder.listing();
    assert_eq!(kept.files.len(), 2);
    let file = folder.file("drive", WAIT).unwrap();
    assert!(file.status().closed);
    same(&read_all(&file).unwrap(), bytes, "without the home");
    same_tape(file, bytes);
    let unread = folder.file("b", Reading::Wait(Duration::ZERO)).unwrap();
    let late = read_all(&unread);
    assert!(
        matches!(
            late,
            Err(RemoteError::Late {
                link: Some(TransportError::Link(_)),
                ..
            })
        ),
        "{late:?}"
    );
    let unknown = folder.file("c", WAIT).map(drop);
    assert!(
        matches!(
            unknown,
            Err(RemoteError::Transport(TransportError::Link(_)))
        ),
        "nobody said that there is no such file: {unknown:?}"
    );

    home.set_down(false);
    folder.wait_listing(kept.mark, LONG);
    same(&read_all(&unread.reading(WAIT)).unwrap(), &other, "b");
    let unknown = folder.file("c", WAIT).map(drop);
    assert!(matches!(unknown, Err(RemoteError::NotListed(_))));
    remove(&dir);
}

/// A file that grew at the home since it was read opens at the length it was read at, whose end is here, and grows
/// once the home is back.
#[test]
fn a_file_opens_at_the_length_it_was_read_at() {
    let bytes = small(61);
    let (from, to) = (2 * BLOCK + 7, 4 * BLOCK);
    let dir = scratch("remote_offline_grown");
    let home = Home::default();
    home.show("a", 1, &bytes, from as usize, false);
    look_at(&home, &dir, "a", &bytes[..from as usize]);
    home.show("a", 1, &bytes, to as usize, true);
    // the new length is listed and the file not looked at
    let listed = open(&home, &dir, options(1)).listing();
    assert_eq!(listed.files[0].len, to);

    home.set_down(true);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    let seen = file.status();
    assert_eq!((seen.len, seen.closed), (from, false));
    same(
        &read_all(&file).unwrap(),
        &bytes[..from as usize],
        "as it was",
    );
    home.set_down(false);
    let status = file.wait_status(&seen, LONG);
    assert_eq!((status.len, status.closed), (to, true));
    same(&read_all(&file).unwrap(), &bytes[..to as usize], "as it is");
    remove(&dir);
}

/// A growth followed here is kept with the list too, not only what an open found.
#[test]
fn a_length_that_grew_here_is_kept() {
    let bytes = small(62);
    let dir = scratch("remote_offline_followed");
    let home = Home::default();
    home.show("a", 1, &bytes, 10, false);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes[..10], "before");
    let seen = file.status();
    home.put("a", 1, &bytes);
    assert!(file.wait_status(&seen, LONG).closed);
    drop((file, folder));

    home.set_down(true);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    assert!(file.status().closed);
    same(&read_all(&file).unwrap(), &bytes, "after");
    remove(&dir);
}

/// A file replaced at the home and not looked at since opens as the one that was read, and says so once the home is
/// back.
#[test]
fn a_replaced_file_opens_as_it_was_read() {
    let (old, new) = (small(63), small(64));
    let dir = scratch("remote_offline_replaced");
    let home = Home::of("a", &old);
    look_at(&home, &dir, "a", &old);
    home.put("a", 2, &new);
    drop(open(&home, &dir, options(1)));

    home.set_down(true);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &old, "the one read");
    let seen = file.status();
    assert_eq!(seen.standing, Standing::Current, "nobody said otherwise");
    home.set_down(false);
    assert_eq!(file.wait_status(&seen, LONG).standing, Standing::Replaced);
    same(&read_all(&file).unwrap(), &old, "still");
    let again = folder.file("a", WAIT).unwrap();
    same(&read_all(&again).unwrap(), &new, "the new one");
    // the last handle keeps the list
    drop((file, again, folder));

    // the newest one read is the one kept
    home.set_down(true);
    let folder = open(&home, &dir, options(2));
    let file = folder.file("a", WAIT).unwrap();
    same(
        &read_all(&file).unwrap(),
        &new,
        "the new one without the home",
    );
    remove(&dir);
}

/// With nothing kept a folder opens empty and waits for the home. Another scope's list is nothing kept.
#[test]
fn a_folder_with_nothing_kept_opens_empty() {
    let bytes = small(65);
    let dir = scratch("remote_offline_empty");
    let home = Home::of("a", &bytes);
    look_at(&home, &dir, "a", &bytes);
    home.set_down(true);
    let scoped = ww_tape_remote::RemoteOptions {
        scope: "another".to_owned(),
        ..options(1)
    };
    let folder = open(&home, &dir, scoped);
    let kept = folder.listing();
    assert_eq!(kept.files, []);
    home.set_down(false);
    folder.wait_listing(kept.mark, LONG);
    let file = folder.file("a", WAIT).unwrap();
    same(
        &read_block(&file, 0).unwrap(),
        &bytes[..BLOCK as usize],
        "a",
    );
    assert_eq!(file.size().unwrap(), bytes.len() as u64);
    remove(&dir);
}

/// A damaged list is none, and a clear leaves none.
#[test]
fn a_damaged_or_cleared_list_is_not_opened() {
    let bytes = small(66);
    let dir = scratch("remote_offline_damaged");
    let home = Home::of("a", &bytes);
    for clear in [false, true] {
        home.set_down(false);
        look_at(&home, &dir, "a", &bytes);
        home.set_down(true);
        let lists: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("list-")
            })
            .collect();
        assert_eq!(lists.len(), 1);
        if clear {
            let cache = ww_tape_remote::BlockCache::open(&dir, super::ROOMY).unwrap();
            cache.clear().unwrap();
            assert!(!lists[0].exists());
        } else {
            let mut list = std::fs::read(&lists[0]).unwrap();
            let middle = list.len() / 2;
            list[middle] ^= 1;
            std::fs::write(&lists[0], list).unwrap();
        }
        assert_eq!(open(&home, &dir, options(1)).listing().files, []);
    }
    remove(&dir);
}
