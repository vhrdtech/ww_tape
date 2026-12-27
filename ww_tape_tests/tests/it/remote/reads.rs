//! Reads through a home whose answers come in any order, fail, or never come.

use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ww_tape::{ByteSource, TapeReader};
use ww_tape_remote::{
    FILE_LEN_MAX, GENERATION_LEN_MAX, Generation, ListedFile, Listing, NAME_LEN_MAX, News, Reading,
    RemoteError, RemoteFolder, RemoteOptions, TransportError, View,
};

use super::home::{Fault, Home};
use super::{
    BLOCK, WAIT, block_range, open, options, read_all, read_block, same, scratch, small, tape,
};

/// The tape in `src` reads as the one in `bytes`: its pieces, their blocks and their hashes.
pub(super) fn same_tape<S: ByteSource>(src: S, bytes: &[u8])
where
    S::Error: Debug,
{
    let got = TapeReader::open(src).unwrap();
    let want = TapeReader::open(bytes).unwrap();
    assert_eq!(got.pieces(), want.pieces());
    for piece in 0..want.pieces().len() {
        assert_eq!(got.entries(piece).unwrap(), want.entries(piece).unwrap());
        got.verify(piece).unwrap();
    }
}

/// `0..n` in an order of its own for each `seed`.
fn shuffled(n: u64, seed: u64) -> Vec<u64> {
    let mut order: Vec<u64> = (0..n).collect();
    order.sort_by_key(|k| {
        let hash = blake3::hash(&[seed.to_le_bytes(), k.to_le_bytes()].concat());
        *hash.as_bytes()
    });
    order
}

/// Whatever block comes first, each reads as the file's once it is here, those not here say so, and the tape is the
/// file in the end.
#[test]
fn a_tape_is_the_file_at_any_order_of_arrival() {
    let bytes = tape();
    let len = bytes.len() as u64;
    let blocks = len.div_ceil(BLOCK);
    for seed in 0..4 {
        let dir = scratch(&format!("remote_order_{seed}"));
        let home = Home::of("drive", bytes);
        home.shut();
        let folder = open(&home, &dir, options(blocks as usize));
        let view = folder.view();
        let present = folder
            .file("drive", Reading::Present(view.clone()))
            .unwrap();
        let waiting = present.reading(WAIT);
        assert!(!present.ask(&view, 0..len).unwrap());
        home.wait_asked(blocks as usize);
        let order = shuffled(blocks, seed);
        for (k, &block) in order.iter().enumerate() {
            for &absent in &order[k..] {
                match read_block(&present, absent) {
                    Err(RemoteError::NotHere { range }) => {
                        assert_eq!(range, block_range(absent, len));
                    }
                    other => panic!("block {absent} is not here: {other:?}"),
                }
            }
            home.let_through(block);
            let range = block_range(block, len);
            let want = &bytes[range.start as usize..range.end as usize];
            same(&read_block(&waiting, block).unwrap(), want, "waited for");
            same(&read_block(&present, block).unwrap(), want, "present");
        }
        same(&read_all(&present).unwrap(), bytes, "the whole");
        same_tape(present, bytes);
        assert_eq!(folder.stats().fetched.get(), len, "each byte came once");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A tape opened with nothing here: the reader asks for what it needs, several readers at once.
#[test]
fn a_tape_opens_through_waiting_reads() {
    let bytes = tape();
    let dir = scratch("remote_open");
    let folder = open(&Home::of("drive", bytes), &dir, RemoteOptions::default());
    std::thread::scope(|threads| {
        for _ in 0..4 {
            let file = folder.file("drive", WAIT).unwrap();
            threads.spawn(move || same_tape(file, bytes));
        }
    });
    same(
        &read_all(&folder.file("drive", WAIT).unwrap()).unwrap(),
        bytes,
        "the whole",
    );
    assert_eq!(folder.stats().fetched.get(), bytes.len() as u64);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A fetch that fails twice at any block costs only the tries. A short or a long answer counts as a failure.
#[test]
fn a_failure_at_any_block_never_gives_a_wrong_byte() {
    let bytes = small(1);
    let len = bytes.len() as u64;
    for fault in [Fault::Link, Fault::Short, Fault::Long, Fault::Panic] {
        for block in 0..len.div_ceil(BLOCK) {
            let dir = scratch("remote_fail");
            let home = Home::of("a", &bytes);
            home.fail(block * BLOCK, fault, 2);
            let folder = open(&home, &dir, options(3));
            let file = folder.file("a", WAIT).unwrap();
            let what = format!("{fault:?} at block {block}");
            same(&read_all(&file).unwrap(), &bytes, &what);
            assert_eq!(folder.stats().fetched.get(), len, "{what}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

/// A home that refuses a block, or no longer has the file, is told at once; what is here still reads, and the next
/// listing lets the file be asked for again.
#[test]
fn a_home_that_gives_no_more_is_told_at_once() {
    let bytes = small(2);
    let len = bytes.len() as u64;
    let blocks = len.div_ceil(BLOCK);
    for fault in [Fault::Gone, Fault::Refused] {
        for block in 0..blocks {
            let dir = scratch("remote_refused");
            let home = Home::of("a", &bytes);
            home.fail(block * BLOCK, fault, 1);
            let folder = open(&home, &dir, options(1));
            let file = folder.file("a", WAIT).unwrap();
            let read = |b: u64| {
                let range = block_range(b, len);
                let want = &bytes[range.start as usize..range.end as usize];
                same(&read_block(&file, b).unwrap(), want, "a block here");
            };
            (0..blocks).filter(|b| *b != block).for_each(read);
            let refused = read_block(&file, block);
            match (&refused, fault) {
                (Err(RemoteError::Transport(TransportError::Gone)), Fault::Gone)
                | (Err(RemoteError::Transport(TransportError::Refused(_))), Fault::Refused) => {}
                _ => panic!("{fault:?}: {refused:?}"),
            }
            assert!(!refused.unwrap_err().may_come());
            let asked = home.asked().len();
            assert!(read_block(&file, block).is_err(), "not asked again");
            assert_eq!(home.asked().len(), asked);
            (0..blocks).filter(|b| *b != block).for_each(read);

            let seen = folder.listing().mark;
            home.touch();
            folder.wait_listing(seen, super::LONG);
            same(&read_all(&file).unwrap(), &bytes, "after the next listing");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

/// A transport that hangs at any block costs a waiting reader its deadline and no more: the other blocks come.
#[test]
fn a_transport_that_stops_at_any_block_ends_at_the_deadline() {
    let bytes = small(3);
    let len = bytes.len() as u64;
    let blocks = len.div_ceil(BLOCK);
    for block in 0..blocks {
        let dir = scratch("remote_stop");
        let home = Home::of("a", &bytes);
        home.shut();
        (0..blocks)
            .filter(|b| *b != block)
            .for_each(|b| home.let_through(b));
        let folder = open(&home, &dir, options(2));
        let file = folder.file("a", WAIT).unwrap();
        for other in (0..blocks).filter(|b| *b != block) {
            let range = block_range(other, len);
            let want = &bytes[range.start as usize..range.end as usize];
            same(&read_block(&file, other).unwrap(), want, "another block");
        }
        // it never comes, so any deadline passes
        let hasty = file.reading(Reading::Wait(Duration::from_millis(1)));
        match read_all(&hasty) {
            Err(RemoteError::Late { range, link: None }) => {
                assert_eq!(range, block_range(block, len));
            }
            other => panic!("block {block}: {other:?}"),
        }
        home.open_gate();
        same(&read_all(&file).unwrap(), &bytes, "once it goes on");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// With every thread kept by a transport that never answers and a reader waiting for the same bytes, a present read
/// still answers: the test ends.
#[test]
fn a_present_read_never_waits() {
    let bytes = small(4);
    let len = bytes.len() as u64;
    let dir = scratch("remote_present");
    let home = Home::of("a", &bytes);
    home.shut();
    let folder = open(&home, &dir, options(1));
    let view = folder.view();
    let file = folder.file("a", Reading::Present(view.clone())).unwrap();
    std::thread::scope(|threads| {
        let waiting = file.reading(WAIT);
        let reader = threads.spawn(move || read_all(&waiting).unwrap());
        home.wait_asked(1);
        for _ in 0..100 {
            match read_all(&file) {
                Err(e @ RemoteError::NotHere { .. }) => assert!(e.may_come()),
                other => panic!("nothing came: {other:?}"),
            }
            assert!(!file.ask(&view, 5..len).unwrap());
            assert_eq!(file.status().len, len);
            assert_eq!(folder.listing().files.len(), 1);
            view.renew();
        }
        assert_eq!(
            home.asked().len(),
            1,
            "the one thread hangs in its first request"
        );
        // now it answers, and what came is here
        home.open_gate();
        same(&reader.join().unwrap(), &bytes, "the waiting reader");
        same(&read_all(&file).unwrap(), &bytes, "the present one");
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// The newest ask goes first, and what no view wants any more is not fetched.
#[test]
fn what_is_shown_now_goes_first() {
    let bytes = small(5);
    let dir = scratch("remote_first");
    let home = Home::of("a", &bytes);
    home.shut();
    let folder = open(&home, &dir, options(1));
    let (gone, renewed, shown) = (folder.view(), folder.view(), folder.view());
    let file = folder.file("a", Reading::Present(shown.clone())).unwrap();
    let ask = |view: &View, block: u64| {
        assert!(
            !file
                .ask(view, block_range(block, bytes.len() as u64))
                .unwrap()
        )
    };
    ask(&renewed, 0);
    home.wait_asked(1);
    ask(&gone, 1);
    ask(&renewed, 4);
    ask(&shown, 2);
    ask(&shown, 3);
    drop(gone);
    renewed.renew();
    home.open_gate();
    // block 2 is the last one wanted
    read_block(&file.reading(WAIT), 2).unwrap();
    let blocks: Vec<u64> = home.asked().iter().map(|r| r.start / BLOCK).collect();
    assert_eq!(blocks, [0, 3, 2]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Neighbours go in one request, up to the length set.
#[test]
fn neighbours_go_in_one_request() {
    let bytes = small(6);
    let dir = scratch("remote_neighbours");
    let home = Home::of("a", &bytes);
    let folder = open(
        &home,
        &dir,
        RemoteOptions {
            request_len_max: exact_units::Bytes::new(3 * BLOCK),
            ..options(1)
        },
    );
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes, "the whole");
    assert_eq!(home.asked(), [0..3 * BLOCK, 3 * BLOCK..bytes.len() as u64]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A deadline that passes while the home is not reached says why. Once it is reached again, reads go on by
/// themselves, and both are told.
#[test]
fn a_lost_link_is_told_and_comes_back() {
    let bytes = small(7);
    let dir = scratch("remote_link");
    let home = Home::of("a", &bytes);
    let told = Arc::new(Mutex::new(Vec::new()));
    let (tell, heard) = std::sync::mpsc::channel();
    let folder = open(
        &home,
        &dir,
        RemoteOptions {
            on_news: Some(Arc::new({
                let told = told.clone();
                move |news: &News| {
                    told.lock().unwrap().push(news.clone());
                    // the test may have ended
                    tell.send(news.clone()).ok();
                }
            })),
            ..options(1)
        },
    );
    let wait_for = |news: News| while heard.recv_timeout(super::LONG).unwrap() != news {};
    let file = folder.file("a", WAIT).unwrap();
    home.set_down(true);
    wait_for(News::LinkLost);
    assert!(matches!(folder.link_error(), Some(TransportError::Link(_))));
    match read_all(&file.reading(Reading::Wait(Duration::ZERO))) {
        Err(RemoteError::Late {
            link: Some(TransportError::Link(_)),
            ..
        }) => {}
        other => panic!("the link is down: {other:?}"),
    }
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| read_all(&file).unwrap());
        home.set_down(false);
        same(&reader.join().unwrap(), &bytes, "after the link came back");
    });
    wait_for(News::LinkBack);
    assert!(folder.link_error().is_none());
    let told = told.lock().unwrap();
    assert!(told.contains(&News::Arrived("a".to_owned())), "{told:?}");
    drop(told);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A read past the end and a name the home doesn't list are errors of their own.
#[test]
fn a_read_past_the_end_is_refused() {
    let bytes = small(8);
    let len = bytes.len() as u64;
    let dir = scratch("remote_past");
    let folder = open(&Home::of("a", &bytes), &dir, options(1));
    let file = folder.file("a", WAIT).unwrap();
    let past = file.read_at(len - 1, &mut [0; 2]);
    assert!(
        matches!(past, Err(RemoteError::PastEnd { end, len: l }) if end == len + 1 && l == len),
        "{past:?}"
    );
    file.read_at(len, &mut []).unwrap();
    assert!(matches!(
        folder.file("b", WAIT).map(drop),
        Err(RemoteError::NotListed(name)) if name == "b"
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A listing past a cap, or with a name twice, is refused before anything is made of it.
#[test]
fn a_listing_past_the_caps_is_refused() {
    let dir = scratch("remote_caps");
    let file = |name: &str| ListedFile {
        name: name.to_owned(),
        generation: Generation::new([1]),
        len: 1,
        closed: true,
    };
    let long_name = file(&"n".repeat(NAME_LEN_MAX + 1));
    let long_generation = ListedFile {
        generation: Generation::new(vec![0; GENERATION_LEN_MAX + 1]),
        ..file("a")
    };
    let long_file = ListedFile {
        len: FILE_LEN_MAX + 1,
        ..file("a")
    };
    for files in [
        vec![long_name],
        vec![long_generation],
        vec![long_file],
        vec![file("a"), file("a")],
    ] {
        let home = Home::default();
        home.list_as(Listing {
            files,
            ..Listing::default()
        });
        let cache = ww_tape_remote::BlockCache::open(&dir, super::ROOMY).unwrap();
        let refused = RemoteFolder::open(home, &cache, options(1)).map(drop);
        assert!(
            matches!(
                refused,
                Err(RemoteError::Transport(TransportError::Listing(_)))
            ),
            "{refused:?}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
