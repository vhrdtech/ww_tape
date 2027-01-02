//! Exact ranges: many in one request, kept beside the blocks, and never a byte that was not fetched.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use exact_units::Bytes;
use ww_tape::ByteSource;
use ww_tape_remote::{
    ANSWER_LEN_MAX, BlockCache, ChangeMark, Generation, Listing, RANGES_MAX, Reading, RemoteError,
    RemoteFile, RemoteFolder, Transport, TransportError, check_ranges,
};

use super::home::{Fault, Home};
use super::{
    BLOCK, WAIT, entries, noise, options, read_all, remove, same, scratch, small, wait_closed,
};

/// What an answer to a request for ranges has wrong.
#[derive(Copy, Clone, Debug)]
enum Wrong {
    /// The last range lacks.
    Fewer,
    /// One range too many.
    More,
    /// The first range is one byte short, the second one byte longer: the sum is right.
    Shifted,
}

/// A [Home] whose link takes `max` ranges in a request.
#[derive(Clone)]
pub(super) struct Many {
    home: Home,
    max: usize,
    /// The ranges of each request.
    requests: Arc<Mutex<Vec<Vec<Range<u64>>>>>,
    /// What the next answers of several ranges have wrong.
    wrong: Arc<Mutex<Vec<Wrong>>>,
}

impl Many {
    pub(super) fn new(home: &Home, max: usize) -> Self {
        Self {
            home: home.clone(),
            max,
            requests: Arc::default(),
            wrong: Arc::default(),
        }
    }

    pub(super) fn requests(&self) -> Vec<Vec<Range<u64>>> {
        self.requests.lock().unwrap().clone()
    }

    fn open(&self, dir: &Path, limit: u64) -> RemoteFolder {
        let cache = BlockCache::open(dir, Bytes::new(limit)).unwrap();
        let options = ww_tape_remote::RemoteOptions {
            request_len_max: ANSWER_LEN_MAX,
            in_flight_max: NonZeroUsize::MIN,
            ..options(1)
        };
        RemoteFolder::open(self.clone(), &cache, options).unwrap()
    }
}

impl Transport for Many {
    fn list(&self) -> Result<Listing, TransportError> {
        self.home.list()
    }

    fn changed(&self, seen: ChangeMark, max: Duration) -> Result<Option<Listing>, TransportError> {
        self.home.changed(seen, max)
    }

    fn fetch(
        &self,
        name: &str,
        generation: &Generation,
        range: Range<u64>,
        out: &mut Vec<u8>,
    ) -> Result<(), TransportError> {
        self.requests.lock().unwrap().push(vec![range.clone()]);
        self.home.fetch(name, generation, range, out)
    }

    fn ranges_max(&self) -> usize {
        self.max
    }

    fn fetch_ranges(
        &self,
        name: &str,
        generation: &Generation,
        ranges: &[Range<u64>],
        out: &mut Vec<Vec<u8>>,
    ) -> Result<(), TransportError> {
        assert!(ranges.len() <= self.max, "{} ranges", ranges.len());
        check_ranges(ranges, u64::MAX).unwrap();
        self.requests.lock().unwrap().push(ranges.to_vec());
        for range in ranges {
            let mut bytes = Vec::new();
            self.home
                .fetch(name, generation, range.clone(), &mut bytes)?;
            out.push(bytes);
        }
        match self.wrong.lock().unwrap().pop() {
            None => {}
            Some(Wrong::Fewer) => drop(out.pop()),
            Some(Wrong::More) => out.push(vec![1]),
            Some(Wrong::Shifted) => {
                let last = out[0].pop().unwrap();
                out[1].insert(0, last);
            }
        }
        Ok(())
    }
}

pub(super) fn read(file: &RemoteFile, range: &Range<u64>) -> Result<Vec<u8>, RemoteError> {
    let mut out = vec![0; (range.end - range.start) as usize];
    file.read_at(range.start, &mut out)?;
    Ok(out)
}

pub(super) fn part(bytes: &[u8], range: &Range<u64>) -> Vec<u8> {
    bytes[range.start as usize..range.end as usize].to_vec()
}

/// Ask for `ranges` and read each as it comes, waiting.
fn fetch_all(folder: &RemoteFolder, name: &str, bytes: &[u8], ranges: &[Range<u64>]) {
    let file = folder.file(name, WAIT).unwrap();
    let view = folder.view();
    file.ask_ranges(&view, ranges).unwrap();
    for range in ranges {
        let got = read(&file, range).unwrap();
        same(&got, &part(bytes, range), &format!("{range:?}"));
    }
}

/// The three ranges most tests take: apart, in one block and in two.
const APART: [Range<u64>; 3] = [
    100..300,
    2 * BLOCK - 50..2 * BLOCK + 50,
    3 * BLOCK + 7..3 * BLOCK + 2000,
];

/// A question whether bytes are here fetches nothing, is true of exactly the ranges that came, and false past the end.
#[test]
fn asking_what_is_here_fetches_nothing() {
    let bytes = small(80);
    let dir = scratch("remote_is_here");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    let asked = BLOCK - 100..BLOCK + 100;
    let before = link.requests().len();
    assert!(!file.is_here(asked.clone()));
    assert_eq!(link.requests().len(), before, "it asks for nothing");

    fetch_all(&folder, "a", &bytes, std::slice::from_ref(&asked));
    let after = link.requests().len();
    assert!(file.is_here(asked.clone()), "over the edge of two parts");
    assert!(!file.is_here(asked.start - 1..asked.end));
    assert!(!file.is_here(asked.start..asked.end + 1));
    let len = bytes.len() as u64;
    assert!(!file.is_here(len - 1..len + 1), "past the end");
    assert_eq!(link.requests().len(), after, "it asks for nothing");
    drop((file, folder));
    remove(&dir);
}

#[test]
fn many_ranges_come_in_one_request_and_stay() {
    let bytes = small(80);
    let dir = scratch("remote_ranges");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    fetch_all(&folder, "a", &bytes, &APART);
    assert_eq!(link.requests(), [APART.to_vec()], "no block, no more bytes");
    assert_eq!(folder.stats().ranges, 3);
    assert_eq!(folder.stats().fetched.get(), 200 + 100 + 1993);
    drop(folder);
    wait_closed(&dir);

    // without the home, from the disk
    home.set_down(true);
    let folder = link.open(&dir, 1 << 30);
    let view = folder.view();
    let file = folder.file("a", Reading::Present(view.clone())).unwrap();
    assert!(file.ask_ranges(&view, &APART).unwrap(), "all are here");
    for range in &APART {
        same(&read(&file, range).unwrap(), &part(&bytes, range), "kept");
        for beside in [range.start - 1..range.end, range.start..range.end + 1] {
            let late = read(&file, &beside);
            assert!(late.is_err(), "a byte beside {range:?} was never fetched");
        }
    }
    drop((file, folder));
    remove(&dir);
}

/// Reads, asks, closings and lost caches in any order, at every kind of link, with the cache roomy, small or without any
/// room: what a read gives are the file's bytes, and only bytes that were fetched.
#[test]
fn no_order_of_asks_gives_a_byte_that_was_not_fetched() {
    let bytes = noise(81, 3 * BLOCK + 500);
    let len = bytes.len() as u64;
    for seed in 1..=24_u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut random = |below: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % below
        };
        let dir = scratch("remote_ranges_any");
        let home = Home::of("a", &bytes);
        let link = Many::new(&home, [1, 3, RANGES_MAX][(seed % 3) as usize]);
        let limit = [1 << 30, 2 * BLOCK, 0][(seed / 3 % 3) as usize];
        let mut folder = link.open(&dir, limit);
        // places near each other, so that ranges meet and overlap
        let some = |random: &mut dyn FnMut(u64) -> u64| {
            let near = [0, BLOCK - 600, 2 * BLOCK - 300, len - 1200][random(4) as usize];
            let start = near + random(1000);
            start..(start + 1 + random(700)).min(len)
        };
        for step in 0..60 {
            let view = folder.view();
            let file = folder.file("a", WAIT).unwrap();
            let present = file.reading(Reading::Present(view.clone()));
            match random(8) {
                0..=3 => {
                    let ranges: Vec<_> = (0..=random(6)).map(|_| some(&mut random)).collect();
                    file.ask_ranges(&view, &ranges).unwrap();
                    if random(3) > 0 {
                        for range in &ranges {
                            let got = read(&file, range).unwrap();
                            same(&got, &part(&bytes, range), "a read that waits");
                        }
                    }
                }
                4..=5 => {
                    let range = some(&mut random);
                    // asked after the read: what it gave had been asked for by then
                    let got = read(&present, &range);
                    let asked = home.asked();
                    if let Ok(got) = got {
                        same(&got, &part(&bytes, &range), "a read at once");
                        let came = |b: u64| asked.iter().any(|r| r.contains(&b));
                        assert!(
                            range.clone().all(came),
                            "{range:?}: seed {seed} step {step}"
                        );
                    }
                }
                6 => {
                    let range = some(&mut random);
                    let got = read(&file, &range).unwrap();
                    same(&got, &part(&bytes, &range), "a read of blocks");
                }
                _ => {
                    drop((file, present, view, folder));
                    wait_closed(&dir);
                    folder = link.open(&dir, limit);
                }
            }
        }
        drop(folder);
        remove(&dir);
    }
}

/// A wrong answer reaches neither a reader nor the cache, and the request is made again.
#[test]
fn an_answer_that_is_not_what_was_asked_is_an_error_of_the_link() {
    let bytes = small(82);
    for wrong in [Wrong::Fewer, Wrong::More, Wrong::Shifted] {
        let dir = scratch("remote_ranges_wrong");
        let home = Home::of("a", &bytes);
        let link = Many::new(&home, RANGES_MAX);
        link.wrong.lock().unwrap().push(wrong);
        let folder = link.open(&dir, 1 << 30);
        fetch_all(&folder, "a", &bytes, &APART);
        assert_eq!(link.requests(), [APART.to_vec(), APART.to_vec()]);
        assert_eq!(folder.stats().requests, 1, "{wrong:?}: one good answer");
        drop(folder);
        remove(&dir);
    }
    for fault in [Fault::Link, Fault::Short, Fault::Long, Fault::Panic] {
        let dir = scratch("remote_ranges_fault");
        let home = Home::of("a", &bytes);
        home.fail(APART[1].start, fault, 2);
        let folder = Many::new(&home, RANGES_MAX).open(&dir, 1 << 30);
        fetch_all(&folder, "a", &bytes, &APART);
        drop(folder);
        remove(&dir);
    }
}

/// The generation holds for all ranges of an answer: a file replaced gives none.
#[test]
fn a_file_replaced_gives_no_range() {
    let bytes = small(83);
    let dir = scratch("remote_ranges_gone");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    home.fail(APART[2].start, Fault::Gone, usize::MAX);
    let view = folder.view();
    file.ask_ranges(&view, &APART).unwrap();
    let got = read(&file, &APART[0]);
    assert!(got.is_err(), "{got:?}");
    assert_eq!(link.requests().len(), 1, "not asked again");
    drop((file, folder));
    remove(&dir);
}

/// No request is past the limits, whatever is asked for at once.
#[test]
fn a_long_ask_goes_in_several_requests() {
    let bytes = noise(84, 5 << 20);
    let dir = scratch("remote_ranges_long");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let many: Vec<_> = (0..1500).map(|k| k * 1000..k * 1000 + 10).collect();
    fetch_all(&folder, "a", &bytes, &many);
    let counts: Vec<_> = link.requests().iter().map(Vec::len).collect();
    assert_eq!(counts, [RANGES_MAX, 1500 - RANGES_MAX]);
    let long = 1_600_000..bytes.len() as u64;
    fetch_all(&folder, "a", &bytes, std::slice::from_ref(&long));
    drop(folder);
    remove(&dir);
}

/// A link of one range a request makes no more requests than for whole blocks, and fetches fewer bytes.
#[test]
fn a_link_of_one_range_joins_near_ones() {
    let bytes = noise(85, 12 * BLOCK);
    let dir = scratch("remote_ranges_one");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, 1);
    let folder = link.open(&dir, 1 << 30);
    let ranges = [
        10..20,
        5000..5010,
        BLOCK + 5..BLOCK + 9,
        9 * BLOCK..9 * BLOCK + 4,
    ];
    fetch_all(&folder, "a", &bytes, &ranges);
    let mut asked = home.asked();
    asked.sort_by_key(|r| r.start);
    assert_eq!(asked, [10..BLOCK + 9, 9 * BLOCK..9 * BLOCK + 4]);
    drop(folder);
    remove(&dir);
}

/// The files of the only entry in `dir`, by name.
fn files_of(dir: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let entry = &entries(dir)[0];
    let files = ["blocks", "hashes", "ranges"];
    files
        .map(|name| (name, std::fs::read(entry.join(name)).unwrap()))
        .to_vec()
}

/// A process that knows no ranges sees the entry without its file `ranges`: no block is there for it, the bytes of the
/// ranges notwithstanding. What it keeps then and what was kept before both read afterwards.
#[test]
fn a_block_that_ranges_fill_in_part_is_absent_without_them() {
    let bytes = small(86);
    let dir = scratch("remote_ranges_older");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let whole = 0..BLOCK;
    fetch_all(&link.open(&dir, 1 << 30), "a", &bytes, &APART);
    // the block's every byte, and yet not its record
    fetch_all(
        &link.open(&dir, 1 << 30),
        "a",
        &bytes,
        std::slice::from_ref(&whole),
    );
    wait_closed(&dir);
    let (_, hashes) = &files_of(&dir)[1];
    assert!(
        hashes[48..].iter().all(|b| *b == 0),
        "no record of a block is written for ranges"
    );
    let path = entries(&dir)[0].join("ranges");
    let ranges = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    home.set_down(true);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", Reading::Present(folder.view())).unwrap();
    assert!(read(&file, &whole).is_err(), "no block is there");
    drop((file, folder));
    home.set_down(false);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes, "fetched whole");
    drop((file, folder));
    wait_closed(&dir);

    std::fs::write(&path, ranges).unwrap();
    home.set_down(true);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    same(&read_all(&file).unwrap(), &bytes, "blocks and ranges");
    drop((file, folder));
    remove(&dir);
}

/// A kill while ranges are kept: each of the two files as before, after, half written, or long enough but of zeros.
#[test]
fn a_kill_while_ranges_are_kept_never_gives_a_wrong_byte() {
    let bytes = small(87);
    let dir = scratch("remote_ranges_kill");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    fetch_all(&link.open(&dir, 1 << 30), "a", &bytes, &APART[..1]);
    wait_closed(&dir);
    let before = files_of(&dir);
    fetch_all(&link.open(&dir, 1 << 30), "a", &bytes, &APART);
    wait_closed(&dir);
    let after = files_of(&dir);
    let entry = entries(&dir)[0].clone();
    for (b, blocks) in super::crashes::torn(&before[0].1, &after[0].1)
        .iter()
        .enumerate()
    {
        for (r, ranges) in super::crashes::torn(&before[2].1, &after[2].1)
            .iter()
            .enumerate()
        {
            std::fs::write(entry.join("blocks"), blocks).unwrap();
            std::fs::write(entry.join("ranges"), ranges).unwrap();
            home.set_down(true);
            let folder = link.open(&dir, 1 << 30);
            let file = folder.file("a", Reading::Present(folder.view())).unwrap();
            for range in &APART {
                if let Ok(got) = read(&file, range) {
                    let what = format!("blocks {b}, ranges {r}, {range:?}");
                    same(&got, &part(&bytes, range), &what);
                }
            }
            drop((file, folder));
            home.set_down(false);
            fetch_all(&link.open(&dir, 1 << 30), "a", &bytes, &APART);
            wait_closed(&dir);
        }
    }
    remove(&dir);
}

/// Two processes with one cache: the one that keeps nothing reads what the other kept after it opened.
#[test]
fn a_second_folder_reads_the_ranges_the_first_keeps() {
    let bytes = small(88);
    let dir = scratch("remote_ranges_two");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let first = link.open(&dir, 1 << 30);
    let kept = first.file("a", WAIT).unwrap();
    let second = link.open(&dir, 1 << 30);
    let file = second.file("a", Reading::Present(second.view())).unwrap();
    fetch_all(&first, "a", &bytes, &APART);
    let asked: BTreeSet<u64> = home.asked().iter().map(|r| r.start).collect();
    for range in &APART {
        same(&read(&file, range).unwrap(), &part(&bytes, range), "second");
    }
    let after: BTreeSet<u64> = home.asked().iter().map(|r| r.start).collect();
    assert_eq!(asked, after, "nothing fetched twice");
    drop((kept, file, first, second));
    remove(&dir);
}

/// Ranges count for the limit, and go with their file.
#[test]
fn ranges_count_for_the_limit() {
    let dir = scratch("remote_ranges_limit");
    let home = Home::default();
    for name in ["a", "b"] {
        home.put(name, 1, &small(name.as_bytes()[0]));
    }
    let link = Many::new(&home, RANGES_MAX);
    let cache = BlockCache::open(&dir, Bytes::new(3000)).unwrap();
    let folder = link.open(&dir, 3000);
    fetch_all(&folder, "a", &small(b'a'), &APART);
    wait_closed(&dir);
    assert_eq!(cache.usage().unwrap().kept.get(), 2293);
    fetch_all(&folder, "b", &small(b'b'), &APART);
    wait_closed(&dir);
    let usage = cache.usage().unwrap();
    assert_eq!((usage.kept.get(), usage.files), (2293, 1), "a was evicted");
    drop(folder);
    remove(&dir);
}

/// What nobody wants any more is not fetched, and what two views want stays wanted by the other.
#[test]
fn a_view_that_moved_on_wants_no_range() {
    let bytes = small(89);
    let dir = scratch("remote_ranges_view");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    home.shut();
    let first = folder.view();
    file.ask_ranges(&first, &APART[..1]).unwrap();
    home.wait_asked(1);
    // both wait behind the first request
    let (gone, stays) = (folder.view(), folder.view());
    file.ask_ranges(&gone, &APART[1..]).unwrap();
    file.ask_ranges(&stays, &APART[2..]).unwrap();
    gone.renew();
    home.open_gate();
    same(
        &read(&file, &APART[2]).unwrap(),
        &part(&bytes, &APART[2]),
        "still wanted",
    );
    let asked = link.requests();
    assert_eq!(asked, [vec![APART[0].clone()], vec![APART[2].clone()]]);
    drop((file, folder));
    remove(&dir);
}

/// [ww_tape_remote::RemoteStats::awaited] of a folder.
pub(super) fn awaited(folder: &RemoteFolder) -> u64 {
    folder.stats().awaited.get()
}

/// Bytes that several wait for count once, a request made again adds nothing, and none are left when all came.
#[test]
fn awaited_bytes_count_once_and_end_at_zero() {
    let bytes = small(90);
    let dir = scratch("remote_awaited");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    assert_eq!(awaited(&folder), 0);
    home.shut();
    home.fail(0, Fault::Link, 2);
    let (one, two) = (folder.view(), folder.view());
    file.ask(&one, 0..10).unwrap();
    assert_eq!(awaited(&folder), BLOCK, "a block comes whole");
    file.ask(&two, 5..20).unwrap();
    file.ask_ranges(&two, &APART[..1]).unwrap();
    assert_eq!(awaited(&folder), BLOCK, "the same block");
    for view in [&one, &two] {
        file.ask_ranges(view, &APART[1..]).unwrap();
        assert_eq!(awaited(&folder), BLOCK + 100 + 1993);
    }
    // a block asked for over a range already asked for
    file.ask(&one, 3 * BLOCK..3 * BLOCK + 1).unwrap();
    assert_eq!(awaited(&folder), 2 * BLOCK + 100);
    home.open_gate();
    for range in [&(0..BLOCK), &APART[1], &APART[2]] {
        same(&read(&file, range).unwrap(), &part(&bytes, range), "came");
    }
    // the range under the last block comes for itself
    while awaited(&folder) > 0 {
        std::thread::yield_now();
    }
    assert!(home.asked().iter().filter(|r| r.start == 0).count() >= 3);
    drop((file, folder));
    remove(&dir);
}

/// What was asked for and dropped is not awaited, though its request is under way still.
#[test]
fn a_dropped_request_is_not_awaited() {
    let bytes = small(91);
    let dir = scratch("remote_awaited_dropped");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    home.shut();
    let view = folder.view();
    file.ask_ranges(&view, &APART[..1]).unwrap();
    home.wait_asked(1);
    file.ask_ranges(&view, &APART[1..]).unwrap();
    file.ask(&view, 4 * BLOCK..4 * BLOCK + 1).unwrap();
    assert_eq!(awaited(&folder), 200 + 100 + 1993 + 1000);
    view.renew();
    assert_eq!(awaited(&folder), 0, "nobody waits");
    home.open_gate();
    same(
        &read(&file, &APART[2]).unwrap(),
        &part(&bytes, &APART[2]),
        "read after",
    );
    assert_eq!(awaited(&folder), 0);
    drop((view, file, folder));
    remove(&dir);
}

/// Neither a home that gives no more nor a reader that gave up leaves bytes awaited.
#[test]
fn a_failed_request_is_not_awaited() {
    let bytes = small(92);
    let dir = scratch("remote_awaited_failed");
    let home = Home::of("a", &bytes);
    let link = Many::new(&home, RANGES_MAX);
    let folder = link.open(&dir, 1 << 30);
    let file = folder.file("a", WAIT).unwrap();
    home.set_down(true);
    let late = file.reading(Reading::Wait(Duration::from_millis(20)));
    assert!(matches!(
        read(&late, &APART[1]),
        Err(RemoteError::Late { .. })
    ));
    assert_eq!(awaited(&folder), 0, "the reader gave up");

    home.fail(APART[0].start, Fault::Gone, usize::MAX);
    let view = folder.view();
    file.ask_ranges(&view, &APART[..1]).unwrap();
    file.ask(&view, 3 * BLOCK..3 * BLOCK + 1).unwrap();
    assert_eq!(
        awaited(&folder),
        200 + BLOCK,
        "tried until the link is back"
    );
    home.set_down(false);
    while awaited(&folder) > 0 {
        std::thread::yield_now();
    }
    drop((view, late, file, folder));
    remove(&dir);
}
