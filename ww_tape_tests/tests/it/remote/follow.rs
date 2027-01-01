//! Followers of a chain at the home: what they hand out is what a follower of the same files on this machine does.

use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use std::pin::pin;
use std::task::{Context, Waker};
use std::time::Duration;

use ww_tape::{Integrity, PieceTapes};
use ww_tape_fs::follow::{ChainFollower, Ended, FollowError, FollowOptions, FollowStart};
use ww_tape_fs::piece_name;
use ww_tape_mux::MuxOptions;
use ww_tape_remote::{Reading, RemoteChain, RemoteError, RemoteFolder, View};

use super::home::Home;
use super::{BLOCK, LONG, WAIT, open, options, remove, scratch, tape};
use crate::follow::{OWNER, define, options as chain_options, send};

/// A wait that ends while the home's gate is shut. Another one is made after it, so its length decides nothing.
const SHORT: Duration = Duration::from_millis(20);

/// A block handed out: its piece, its offset and its bytes.
type Seen = (u64, u64, Vec<u8>);
type Follower = ChainFollower<RemoteChain>;

/// A follower of the chain `name` that only a change wakes.
fn follow(folder: &RemoteFolder, name: &str, tapes: PieceTapes, reading: Reading) -> Follower {
    let chain = RemoteChain::new(folder, name, tapes, reading);
    ChainFollower::over(chain, FollowStart::First, LONG).unwrap()
}

/// What a follower of the chain at `path` hands out of what is there now.
fn here(path: &Path, tapes: PieceTapes) -> Vec<Seen> {
    let options = FollowOptions {
        tapes,
        ..FollowOptions::default()
    };
    let mut f = ChainFollower::new(path, options).unwrap();
    let mut seen = Vec::new();
    while let Some(b) = f.try_next().unwrap() {
        seen.push((b.piece, b.offset, b.block.bytes().to_vec()));
    }
    seen
}

/// [here] of one file with the content `bytes`.
fn here_of(bytes: &[u8]) -> Vec<Seen> {
    let dir = scratch("remote_follow_here");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("chain.wwt");
    std::fs::write(&path, bytes).unwrap();
    let seen = here(&path, PieceTapes::One);
    std::fs::remove_dir_all(&dir).unwrap();
    seen
}

/// Wait for blocks until `got` has as many as `want`, and see that they are the same.
#[track_caller]
fn read_to(f: &mut Follower, got: &mut Vec<Seen>, want: &[Seen], what: &str) {
    while got.len() < want.len() {
        let b = f.wait_next_for(LONG).unwrap().expect(what);
        got.push((b.piece, b.offset, b.block.bytes().to_vec()));
    }
    let differs = got.iter().zip(want).position(|(a, b)| a != b);
    assert_eq!(differs, None, "{what}: the first block that differs");
    assert_eq!(got.len(), want.len(), "{what}: blocks");
}

/// A chain in `dir` with `rounds` chunks of each track, cut every `chunks` chunks and closed.
fn write_chain(dir: &Path, chunks: u64, rounds: u64) {
    let options = chain_options(chunks);
    let mux = ww_tape_fs::mux::create(dir, OWNER, 0, &[], options, MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..rounds {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
}

/// The bytes of piece `piece` of the chain in `dir`.
fn piece_of(dir: &Path, piece: u64) -> Vec<u8> {
    std::fs::read(dir.join(piece_name(piece))).unwrap()
}

/// The name of piece `piece` at the home.
fn name_of(piece: u64) -> String {
    format!("chain/{}", piece_name(piece))
}

/// Both ways to read, the second for a view of its own.
fn readings(folder: &RemoteFolder) -> [Reading; 2] {
    let view: View = folder.view();
    [WAIT, Reading::Present(view)]
}

/// A file that grows by lengths that fall anywhere in its blocks, then closes: every block once and in order.
#[test]
fn a_file_that_grows_is_followed_to_its_close() {
    let bytes = tape();
    let len = bytes.len();
    let steps: Vec<(usize, Vec<Seen>)> = [1000, BLOCK as usize + 7, len / 2, len - 1, len]
        .into_iter()
        .map(|to| (to, here_of(&bytes[..to])))
        .collect();
    for which in 0..2 {
        let dir = scratch("remote_follow_growth");
        let home = Home::default();
        home.show("drive", 1, bytes, 0, false);
        let folder = open(&home, &dir, options(3));
        let reading = readings(&folder)[which].clone();
        let mut f = follow(&folder, "drive", PieceTapes::One, reading);
        assert!(f.is_woken(), "a change ends its waits");
        let mut got = Vec::new();
        for (to, want) in &steps {
            home.show("drive", 1, bytes, *to, *to == len);
            read_to(&mut f, &mut got, want, &format!("{to} bytes, way {which}"));
        }
        assert!(f.wait_next_for(LONG).unwrap().is_none());
        assert!(f.is_closed());
        drop(f);
        drop(folder);
        remove(&dir);
    }
}

/// A chain that isn't there yet, then has pieces: the follower moves from file to file, a labelled one included.
#[test]
fn the_pieces_of_a_directory_are_followed() {
    let source = scratch("remote_follow_pieces_source");
    write_chain(&source, 4, 6);
    let want = here(&source, PieceTapes::Each);
    let last = want.last().unwrap().0;
    assert!(last >= 3, "{last}");

    let dir = scratch("remote_follow_pieces");
    let home = Home::default();
    home.put("chain/notes.txt", 1, b"no piece");
    home.put("other/00000000.wwt", 1, b"no piece of this chain");
    let folder = open(&home, &dir, options(2));
    let mut f = follow(&folder, "chain", PieceTapes::Each, WAIT);
    assert!(f.try_next().unwrap().is_none(), "nothing there yet");
    let mut got = Vec::new();
    for piece in 0..=last {
        let name = if piece == 1 {
            "chain/00000001-bench.wwt".to_owned()
        } else {
            name_of(piece)
        };
        home.put(&name, 1, &piece_of(&source, piece));
        let end = want.iter().filter(|(p, ..)| *p <= piece).count();
        read_to(&mut f, &mut got, &want[..end], &name);
    }
    assert!(f.is_closed());
    std::fs::remove_dir_all(&source).unwrap();
    remove(&dir);
}

/// The pieces after the one read were trimmed before the follower got there: it goes on at the first one left.
#[test]
fn a_trimmed_piece_is_passed_over() {
    let source = scratch("remote_follow_trimmed_source");
    write_chain(&source, 4, 6);
    let all = here(&source, PieceTapes::Each);
    let part = |from: u64, to: u64| -> Vec<Seen> {
        let of = all.iter().filter(|(p, ..)| (from..=to).contains(p));
        of.cloned().collect()
    };
    let last = all.last().unwrap().0;
    assert!(last >= 3, "{last}");

    let dir = scratch("remote_follow_trimmed");
    let home = Home::of(&name_of(0), &piece_of(&source, 0));
    let folder = open(&home, &dir, options(2));
    let mut f = follow(&folder, "chain", PieceTapes::Each, WAIT);
    let mut got = Vec::new();
    read_to(&mut f, &mut got, &part(0, 0), "piece 0");
    home.remove(&name_of(0));
    for piece in 3..=last {
        home.put(&name_of(piece), 1, &piece_of(&source, piece));
    }
    let want = [part(0, 0), part(3, last)].concat();
    read_to(&mut f, &mut got, &want, "from piece 3 on");
    assert!(f.is_closed());
    std::fs::remove_dir_all(&source).unwrap();
    remove(&dir);
}

/// A piece removed at the home while it is read, with most of its bytes not here: the follower says so once and goes on at
/// the next.
#[test]
fn a_piece_removed_while_it_is_read_is_left() {
    let bytes = tape();
    let whole = here_of(bytes).len();
    let dir = scratch("remote_follow_removed");
    let home = Home::of(&name_of(0), bytes);
    home.shut();
    home.let_through(0);
    let folder = open(&home, &dir, options(1));
    // a read that waits would wait for the whole file before the first block is handed out
    let [_, present] = readings(&folder);
    let mut f = follow(&folder, "chain", PieceTapes::Each, present);
    let first = f.wait_next_for(LONG).unwrap().unwrap();
    assert_eq!((first.piece, first.offset), (0, 0));

    home.put(&name_of(1), 1, bytes);
    home.remove(&name_of(0));
    home.open_gate();
    let (mut of_first, mut told) = (1, 0);
    let next = loop {
        match f.wait_next_for(LONG) {
            Ok(Some(b)) if b.piece == 1 => break b,
            Ok(Some(_)) => of_first += 1,
            Err(FollowError::Removed { piece: 0 }) => told += 1,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(told, 1, "the piece's end is lost");
    assert_eq!(next.offset, 0);
    assert!(of_first < whole, "all {whole} blocks of piece 0");
    drop(f);
    drop(folder);
    remove(&dir);
}

/// A writer at the home crashed and resumed. The home lists the resumed file as new bytes, and the follower goes on
/// where it was: no block twice, none lost.
#[test]
fn a_resumed_file_listed_as_new_bytes_is_followed_on() {
    let source = scratch("remote_follow_resume_source");
    let mux = ww_tape_fs::mux::create(
        &source,
        OWNER,
        0,
        &[],
        chain_options(1_000_000),
        MuxOptions::default(),
    )
    .unwrap();
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    mux.flush().unwrap();
    // the machine as the crash leaves it: the end of a block that was being written is torn
    let before = piece_of(&source, 0);
    let crashed = scratch("remote_follow_resume_crashed");
    std::fs::create_dir_all(&crashed).unwrap();
    let torn = [&before[..], &before[..100]].concat();
    std::fs::write(crashed.join(piece_name(0)), torn).unwrap();
    drop(senders);
    drop(mux);
    let (mux, _) = ww_tape_fs::mux::resume(
        &crashed,
        OWNER,
        0,
        chain_options(1_000_000),
        MuxOptions::default(),
    )
    .unwrap();
    let senders = define(&mux);
    for k in 6..9 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
    let after = piece_of(&crashed, 0);
    let (first, all) = (here_of(&before), here(&crashed, PieceTapes::Each));
    assert!(first.len() < all.len());
    assert!(all.starts_with(&first), "a resume keeps what was read");

    for which in 0..2 {
        let dir = scratch("remote_follow_resume");
        let home = Home::default();
        home.show(&name_of(0), 1, &before, before.len(), false);
        let folder = open(&home, &dir, options(2));
        let reading = readings(&folder)[which].clone();
        let mut f = follow(&folder, "chain", PieceTapes::Each, reading);
        let mut got = Vec::new();
        read_to(&mut f, &mut got, &first, "before the crash");
        home.put(&name_of(0), 2, &after);
        read_to(&mut f, &mut got, &all, "after the resume");
        assert!(f.is_closed());
        drop(f);
        drop(folder);
        remove(&dir);
    }
    std::fs::remove_dir_all(&source).unwrap();
    std::fs::remove_dir_all(&crashed).unwrap();
}

/// Another recording under the name: the follower says so once and hands out none of it. A new follower reads it from its start.
#[test]
fn a_file_replaced_by_another_is_told() {
    let sources = ["a", "b"].map(|n| scratch(&format!("remote_follow_replaced_{n}")));
    for (source, rounds) in sources.iter().zip([4, 5]) {
        write_chain(source, 1_000_000, rounds);
    }
    let [old, new] = sources.each_ref().map(|source| piece_of(source, 0));
    let dir = scratch("remote_follow_replaced");
    let home = Home::of(&name_of(0), &old);
    let folder = open(&home, &dir, options(2));
    let mut f = follow(&folder, "chain", PieceTapes::Each, WAIT);
    let mut got = Vec::new();
    read_to(&mut f, &mut got, &here_of(&old), "the first recording");
    let mark = folder.listing().mark;
    home.put(&name_of(0), 2, &new);
    folder.wait_listing(mark, LONG);
    let r = f.wait_next_for(LONG).map(|b| b.map(|b| b.offset));
    assert!(
        matches!(r, Err(FollowError::Replaced { piece: 0 })),
        "{r:?}"
    );
    assert!(f.wait_next_for(LONG).unwrap().is_none(), "told once");
    assert_eq!(f.ended(), Some(Ended::Replaced { piece: 0 }));
    let mut f = follow(&folder, "chain", PieceTapes::Each, WAIT);
    let want = here(&sources[1], PieceTapes::Each);
    read_to(&mut f, &mut Vec::new(), &want, "the second recording");
    for source in &sources {
        std::fs::remove_dir_all(source).unwrap();
    }
    drop(f);
    drop(folder);
    remove(&dir);
}

/// A seal writes every block of a closed piece again, and the home lists new bytes: a follower that read the piece to
/// its close stays there.
#[test]
fn a_sealed_piece_is_still_the_one_read() {
    let (_, pieces) = crate::range_hash::write_at(PieceTapes::Each, 0x3a9, Integrity::None);
    let last = pieces.len() as u64 - 1;
    let open_piece = pieces.last().unwrap();
    let source = scratch("remote_follow_sealed_source");
    std::fs::create_dir_all(&source).unwrap();
    let path = source.join(piece_name(last));
    std::fs::write(&path, open_piece).unwrap();
    let want = here(&source, PieceTapes::Each);
    ww_tape_fs::writer::seal(&path, None).unwrap();
    let sealed = std::fs::read(&path).unwrap();
    assert!(sealed != *open_piece, "the seal wrote CRCs");

    let dir = scratch("remote_follow_sealed");
    let home = Home::of(&name_of(last), open_piece);
    let folder = open(&home, &dir, options(2));
    let mut f = follow(&folder, "chain", PieceTapes::Each, WAIT);
    let mut got = Vec::new();
    read_to(&mut f, &mut got, &want, "the piece");
    assert!(f.is_closed());
    let mark = folder.listing().mark;
    home.put(&name_of(last), 2, &sealed);
    folder.wait_listing(mark, LONG);
    assert!(f.try_next().unwrap().is_none(), "nothing new");
    assert!(f.is_closed());
    std::fs::remove_dir_all(&source).unwrap();
    drop(f);
    drop(folder);
    remove(&dir);
}

/// Bytes on their way are told by their kind, with the [RemoteError] inside, and a later read goes on.
#[test]
fn bytes_not_here_are_told_and_come_later() {
    let bytes = tape();
    for (which, kind) in [ErrorKind::TimedOut, ErrorKind::WouldBlock]
        .into_iter()
        .enumerate()
    {
        let dir = scratch("remote_follow_late");
        let home = Home::of("drive", bytes);
        home.shut();
        let folder = open(&home, &dir, options(2));
        let [_, present] = readings(&folder);
        let reading = [Reading::Wait(SHORT), present][which].clone();
        let mut f = follow(&folder, "drive", PieceTapes::One, reading);
        let Err(FollowError::Io(e)) = f.try_next() else {
            panic!("nothing is here");
        };
        assert_eq!(e.kind(), kind);
        let inside = e.get_ref().and_then(|e| e.downcast_ref::<RemoteError>());
        assert!(inside.is_some_and(RemoteError::may_come), "{inside:?}");
        home.open_gate();
        let mut got = Vec::new();
        while !f.is_closed() {
            match f.wait_next_for(LONG) {
                Ok(b) => got.extend(b.map(|b| (b.piece, b.offset, b.block.bytes().to_vec()))),
                Err(FollowError::Io(e)) if e.kind() == ErrorKind::TimedOut => {}
                Err(e) => panic!("{e}"),
            }
        }
        // the close may be known before the last blocks are handed out
        while let Some(b) = f.try_next().unwrap() {
            got.push((b.piece, b.offset, b.block.bytes().to_vec()));
        }
        assert!(got == here_of(bytes), "way {which}: the file's blocks");
        drop(f);
        drop(folder);
        remove(&dir);
    }
}

/// A task waits for growth, and one that gives up ends its wait at once, though the interval is long.
#[test]
fn a_task_waits_for_growth_and_may_give_up() {
    let bytes = tape();
    let dir = scratch("remote_follow_task");
    let home = Home::default();
    home.show("drive", 1, bytes, 0, false);
    let folder = open(&home, &dir, options(2));
    let [_, present] = readings(&folder);
    let mut f = follow(&folder, "drive", PieceTapes::One, present.clone());
    {
        let mut wait = pin!(f.wait_next_async());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(wait.as_mut().poll(&mut cx).is_pending(), "nothing there");
        home.show("drive", 1, bytes, bytes.len(), true);
        let first = smol::block_on(wait).unwrap().unwrap();
        assert_eq!(first.offset, 0);
    }
    let mut other = follow(&folder, "later", PieceTapes::One, present);
    {
        let wait = pin!(other.wait_next_async());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(wait.poll(&mut cx).is_pending(), "no such file yet");
    }
    drop(other);
    drop(f);
    drop(folder);
    remove(&dir);
}
