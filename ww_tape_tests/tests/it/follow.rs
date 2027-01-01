//! Readers of a chain while it is written (READ-6): the mux's progress watch in the writer's process; a follower in
//! another process across cuts, a crash and a resume, which hands out only blocks that check; a track's items
//! decoded as they land; two chains merged by time.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use exact_units::Count;
use ww_tape::chunk::{ChunkHead, ColumnSpec};
use ww_tape::index::IndexPolicy;
use ww_tape::payloads::EncodedPayloads;
use ww_tape::times::EncodedTimes;
use ww_tape::{
    BlockKind, ChainOptions, Cut, CutPolicy, Describe, FileBlocks, ItemNum, Layout, OwnerId,
    PieceStore, PieceTapes, SyncPolicy, TrackId, WriterOptions,
};
use ww_tape_fs::follow::{
    ChainFollower, FollowFrom, FollowOptions, FollowStart, Followed, TimeMerge, TrackItem,
    TrackItems,
};
use ww_tape_mux::{ChunkSender, MuxOptions, TapeMux};

use crate::definitions::base;
use crate::pieces::{chunk, chunk_id, scratch};

pub(crate) const OWNER: OwnerId = OwnerId([0x5f; 32]);
/// Tracks the tests write, `t` of [chunk].
const TRACKS: u64 = 3;
/// The directory [follow_child] writes, when the test binary runs as one.
const CHILD_DIR_ENV: &str = "WW_TAPE_FOLLOW_DIR";
/// `create` or `resume`.
const CHILD_OP_ENV: &str = "WW_TAPE_FOLLOW_OP";
/// A wait a test makes only to read on; never what decides it.
const POLL: Duration = Duration::from_millis(20);

/// A chain cut every `chunks` chunk blocks, with no sync and no checkpoint by time.
pub(crate) fn options(chunks: u64) -> ChainOptions {
    ChainOptions {
        cut: CutPolicy {
            chunks: Count::new(chunks),
            ..CutPolicy::default()
        },
        writer: WriterOptions {
            sync: SyncPolicy::None,
            index: IndexPolicy {
                interval: None,
                ..IndexPolicy::default()
            },
            ..WriterOptions::default()
        },
        tapes: PieceTapes::Each,
    }
}

/// Define [base]'s clock and tracks on `mux`; a sender for each of the first [TRACKS] tracks.
pub(crate) fn define<T>(mux: &TapeMux<T>) -> Vec<ChunkSender<T>>
where
    T: PieceStore + Send + 'static,
    T::Sink: Send,
    T::Key: Send,
    T::Error: Send + Sync + std::fmt::Debug,
{
    for d in &base(Layout::UNALIGNED)[2..] {
        match d {
            Describe::Clock(c) => assert_eq!(mux.define_clock(c.spec()).unwrap(), c.number),
            Describe::Track(t) => assert_eq!(mux.define_track(t.spec()).unwrap(), t.number),
            _ => unreachable!("base holds clocks and tracks after its first two"),
        }
    }
    (0..TRACKS)
        .map(|t| mux.chunks(ww_tape::TrackNum::new(t as u32 + 1)).unwrap())
        .collect()
}

/// Chunk `k` of track `t` with the items of [chunk], times encoded as a reader decodes them, each item's number
/// as its payload.
pub(crate) fn events_chunk(t: u64, k: u64) -> (ChunkHead, Vec<(ColumnSpec, Vec<u8>)>) {
    let (head, _) = chunk(t, k);
    let first = head.first_item.get();
    let starts: Vec<i64> = (first..first + 50)
        .map(|i| i as i64 * 10 + t as i64)
        .collect();
    let payloads: Vec<[u8; 8]> = (first..first + 50).map(u64::to_le_bytes).collect();
    let times = EncodedTimes::encode(&starts, None, None).unwrap();
    let payloads = EncodedPayloads::encode(payloads.iter().map(|p| &p[..])).unwrap();
    let columns = times
        .columns()
        .chain(payloads.columns())
        .map(|(s, b)| (s, b.to_vec()))
        .collect();
    let head = times
        .head
        .chunk_head(head.track_id, head.track_number, head.first_item);
    (head, columns)
}

/// Send chunk `k` of track `t` ([events_chunk]).
pub(crate) fn send<T: PieceStore>(s: &ChunkSender<T>, t: u64, k: u64)
where
    T::Error: std::fmt::Debug,
{
    let (head, columns) = events_chunk(t, k);
    s.send(head, columns).unwrap();
}

/// Not a test of its own: the body of the writer process [Writer] starts. It creates or resumes a chain in
/// [CHILD_DIR_ENV], cut every 4 chunks, and takes commands, one per line on stdin, answering `done` on stdout:
///
/// - `send K0 K1 K2 N`: chunks `K_t .. K_t + N` of each track `t`, a round of the three at a time, then a flush;
/// - `stream`: chunks from 0 on, a flush after each round, until killed (no answer);
/// - `tear`: a flush, then the last block of the newest piece again, its last 10 bytes left out, as a writer killed
///   mid-write leaves it;
/// - `close`: close the chain and end.
#[test]
fn follow_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR_ENV) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let mux = match std::env::var(CHILD_OP_ENV).as_deref() {
        Ok("resume") => {
            ww_tape_fs::mux::resume(&dir, OWNER, 0, options(4), MuxOptions::default())
                .unwrap()
                .0
        }
        _ => {
            ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap()
        }
    };
    let senders = define(&mux);
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["send", from @ .., n] => {
                let from: Vec<u64> = from.iter().map(|w| w.parse().unwrap()).collect();
                for r in 0..n.parse::<u64>().unwrap() {
                    for (t, s) in senders.iter().enumerate() {
                        send(s, t as u64, from[t] + r);
                    }
                }
                mux.flush().unwrap();
            }
            ["stream"] => {
                for k in 0..=u64::MAX {
                    for (t, s) in senders.iter().enumerate() {
                        send(s, t as u64, k);
                    }
                    mux.flush().unwrap();
                }
            }
            ["tear"] => {
                mux.flush().unwrap();
                let path = newest_piece(&dir);
                let bytes = std::fs::read(&path).unwrap();
                let (offset, len) = walk(&bytes).last().map(|(o, b)| (*o, b.len())).unwrap();
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                f.write_all(&bytes[offset as usize..offset as usize + len - 10])
                    .unwrap();
            }
            ["close"] => {
                drop(senders);
                mux.close().unwrap();
                println!("follow-child: done");
                return;
            }
            _ => panic!("no such command: {line}"),
        }
        println!("follow-child: done");
    }
}

/// The newest piece file in `dir`.
fn newest_piece(dir: &Path) -> PathBuf {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    names.pop().unwrap()
}

/// The blocks of `bytes` a Prefix walk reads, with their offsets.
pub(crate) fn walk(bytes: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut w = FileBlocks::new(bytes);
    while let Some(b) = w.next_block() {
        if let Ok(b) = b {
            let bytes = b.bytes().to_vec();
            out.push((w.offset(), bytes));
        }
    }
    out
}

/// The blocks of every piece file of `dir`, as fresh walks read them once the writer is done: (piece, offset, bytes).
fn walk_chain(dir: &Path) -> Vec<(u64, u64, Vec<u8>)> {
    (0..)
        .map_while(|seq| {
            std::fs::read(dir.join(ww_tape_fs::piece_name(seq)))
                .ok()
                .map(|b| (seq, b))
        })
        .flat_map(|(seq, bytes)| walk(&bytes).into_iter().map(move |(o, b)| (seq, o, b)))
        .collect()
}

/// A writer process ([follow_child]).
struct Writer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Writer {
    fn start(dir: &Path, op: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["follow::follow_child", "--exact", "--nocapture"])
            .env_clear()
            // an instrumented run (just coverage) names where the child writes its profile
            .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|f| ("LLVM_PROFILE_FILE", f)))
            .env(CHILD_DIR_ENV, dir)
            .env(CHILD_OP_ENV, op)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    /// Send `command` and wait for its answer.
    fn run(&mut self, command: &str) {
        self.send(command);
        let mut line = String::new();
        while !line.contains("follow-child: done") {
            line.clear();
            assert_ne!(
                self.stdout.read_line(&mut line).unwrap(),
                0,
                "the writer ended at {command}"
            );
        }
    }

    fn send(&mut self, command: &str) {
        writeln!(self.stdin, "{command}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Kill the writer at once, as a crash does (SIGKILL: no core dump).
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn wait(mut self) {
        drop(self.stdin);
        assert!(self.child.wait().unwrap().success());
    }
}

/// What a test saw a follower hand out.
#[derive(Default)]
struct Seen {
    blocks: Vec<Followed>,
    /// Per track, the (first item, count) of each chunk, in the order handed out.
    chunks: BTreeMap<TrackId, Vec<(u64, u64)>>,
}

impl Seen {
    fn take(&mut self, f: Followed) {
        if let Some(c) = f.block.block().chunk() {
            let h = c.head();
            self.chunks
                .entry(h.track_id)
                .or_default()
                .push((h.first_item.get(), u64::from(h.count)));
        }
        self.blocks.push(f);
    }

    /// Take every block there now.
    fn drain(&mut self, f: &mut ChainFollower) {
        while let Some(b) = f.try_next().unwrap() {
            self.take(b);
        }
    }

    /// The item after the last chunk of track `t`, each chunk right after the one before from item 0.
    fn end_of(&self, t: u64) -> u64 {
        let mut end = 0;
        for (first, count) in self.chunks.get(&chunk_id(t)).into_iter().flatten() {
            assert_eq!(*first, end, "track {t}: {:?}", self.chunks);
            end += count;
        }
        end
    }

    /// What was handed out is what fresh walks of the finished files read, block for block.
    fn is_chain_of(&self, dir: &Path) {
        let seen: Vec<(u64, u64, &[u8])> = self
            .blocks
            .iter()
            .map(|f| (f.piece, f.offset, f.block.bytes()))
            .collect();
        let files = walk_chain(dir);
        let files: Vec<(u64, u64, &[u8])> = files
            .iter()
            .map(|(p, o, b)| (*p, *o, b.as_slice()))
            .collect();
        assert_eq!(
            seen.len(),
            files.len(),
            "blocks handed out and in the files"
        );
        assert!(
            seen == files,
            "the blocks handed out are those of the files"
        );
    }
}

/// A follower in another process than the writer reads the chain while it is written: across cuts, at a torn end
/// a crash left (handed out never, read again once a resume cut it back and wrote on), and after the resume to the
/// close. Each step waits for the writer's answer, so the follower reads exactly what the step wrote.
#[test]
fn a_follower_reads_a_chain_another_process_writes_across_a_crash_and_a_resume() {
    let dir = scratch("follow-crash");
    let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let mut seen = Seen::default();
    assert!(f.try_next().unwrap().is_none(), "nothing there yet");

    let mut w = Writer::start(&dir, "create");
    w.run("send 0 0 0 5");
    seen.drain(&mut f);
    assert!(
        f.piece().unwrap() >= 2,
        "cut every 4 chunks: 15 chunks span pieces"
    );
    assert_eq!(
        (0..TRACKS).map(|t| seen.end_of(t)).collect::<Vec<_>>(),
        [250; 3]
    );
    assert_eq!(f.stopped(), None);

    let before = seen.blocks.len();
    w.run("tear");
    seen.drain(&mut f);
    assert_eq!(
        seen.blocks.len(),
        before,
        "a torn block is never handed out"
    );
    assert!(matches!(f.stopped(), Some(Cut::Truncated { .. })));
    w.kill();
    seen.drain(&mut f);
    assert_eq!(seen.blocks.len(), before);

    let mut w = Writer::start(&dir, "resume");
    w.run("send 5 5 5 5");
    seen.drain(&mut f);
    assert_eq!(
        (0..TRACKS).map(|t| seen.end_of(t)).collect::<Vec<_>>(),
        [500; 3]
    );
    w.run("close");
    w.wait();
    seen.drain(&mut f);
    assert!(f.is_closed());
    assert_eq!(f.stopped(), None);
    seen.is_chain_of(&dir);
    let defs = f.definitions();
    assert_eq!(
        defs.tracks().count(),
        TRACKS as usize,
        "the tracks written on"
    );
}

/// A writer killed at no chosen byte while it streams: the follower hands out the valid prefix, the resume goes on
/// from it, and the follower reads on to the close with no item lost or twice.
#[test]
fn a_follower_reads_on_after_a_writer_killed_anywhere() {
    let dir = scratch("follow-kill");
    let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let mut seen = Seen::default();
    let mut w = Writer::start(&dir, "stream");
    w.send("stream");
    while seen.chunks.values().map(Vec::len).sum::<usize>() < 40 {
        if let Some(b) = f.wait_next_for(POLL).unwrap() {
            seen.take(b);
        }
    }
    w.kill();
    seen.drain(&mut f);

    let from: Vec<u64> = (0..TRACKS).map(|t| seen.end_of(t) / 50).collect();
    let mut w = Writer::start(&dir, "resume");
    w.run(&format!("send {} {} {} 3", from[0], from[1], from[2]));
    w.run("close");
    w.wait();
    seen.drain(&mut f);
    assert!(f.is_closed());
    for (t, k) in from.iter().enumerate() {
        assert_eq!(seen.end_of(t as u64), (k + 3) * 50);
    }
    seen.is_chain_of(&dir);
}

/// A writer crashed at any byte, a cut's included: the follower hands out what the crash left, the resume writes on
/// from what it keeps, and the follower reads on to the close, every block once and none the resume took back.
///
/// The crash points are each block's start and end in every piece of a finished chain, and bytes inside each block;
/// each is a prefix of that chain, as the writer leaves it when killed there.
#[test]
fn a_follower_reads_on_after_a_crash_at_any_byte() {
    let whole = scratch("follow-any-whole");
    let mux =
        ww_tape_fs::mux::create(&whole, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..3 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
    // written on after its close: an append head and a second close in the last piece
    let (mux, _) =
        ww_tape_fs::mux::resume(&whole, OWNER, 0, options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for (t, s) in senders.iter().enumerate() {
        send(s, t as u64, 3);
    }
    drop(senders);
    mux.close().unwrap();
    let pieces: Vec<Vec<u8>> = (0..)
        .map_while(|seq| std::fs::read(whole.join(ww_tape_fs::piece_name(seq))).ok())
        .collect();
    assert!(
        pieces.len() >= 3,
        "a cut every 4 chunks: 9 chunks span pieces"
    );

    let mut points = Vec::new();
    for (seq, bytes) in pieces.iter().enumerate() {
        points.push((seq, 0));
        for (offset, block) in walk(bytes) {
            let len = block.len() as u64;
            for at in [
                offset,
                offset + 1,
                offset + len / 2,
                offset + len - 1,
                offset + len,
            ] {
                points.push((seq, at as usize));
            }
        }
    }
    points.sort_unstable();
    points.dedup();
    let dir = scratch("follow-any");
    for (seq, at) in points {
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for (s, bytes) in pieces.iter().enumerate().take(seq + 1) {
            let end = if s == seq { at } else { bytes.len() };
            std::fs::write(dir.join(ww_tape_fs::piece_name(s as u64)), &bytes[..end]).unwrap();
        }
        let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
        let mut seen = Seen::default();
        seen.drain(&mut f);
        let from: Vec<u64> = (0..TRACKS).map(|t| seen.end_of(t) / 50).collect();
        let Ok((mux, _)) =
            ww_tape_fs::mux::resume(&dir, OWNER, 0, options(4), MuxOptions::default())
        else {
            // a crash inside the first piece's head leaves nothing to resume
            assert_eq!((seq, seen.blocks.len()), (0, 0), "crash at {seq}:{at}");
            continue;
        };
        let senders = define(&mux);
        for r in 0..2 {
            for (t, s) in senders.iter().enumerate() {
                send(s, t as u64, from[t] + r);
            }
        }
        drop(senders);
        mux.close().unwrap();
        seen.drain(&mut f);
        assert!(
            f.is_closed(),
            "crash at {seq}:{at}: the follower reads to the close, stopped {:?} in piece {:?}",
            f.stopped(),
            f.piece()
        );
        for (t, k) in from.iter().enumerate() {
            assert_eq!(seen.end_of(t as u64), (k + 2) * 50, "crash at {seq}:{at}");
        }
        seen.is_chain_of(&dir);
    }
}

/// A follower waiting on another thread wakes as the writer writes, and its wait ends at the close.
#[test]
fn a_waiting_follower_wakes_for_each_write_and_ends_at_the_close() {
    let dir = scratch("follow-wake");
    let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let reader = std::thread::spawn(move || {
        let mut seen = Seen::default();
        while let Some(b) = f.wait_next().unwrap() {
            seen.take(b);
        }
        seen
    });
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
        mux.flush().unwrap();
    }
    drop(senders);
    mux.close().unwrap();
    let seen = reader.join().unwrap();
    assert_eq!(
        (0..TRACKS).map(|t| seen.end_of(t)).collect::<Vec<_>>(),
        [300; 3]
    );
    seen.is_chain_of(&dir);
}

/// A wait that only a change of the files ends: a test that hangs here failed.
#[cfg(target_os = "linux")]
const AN_HOUR: Duration = Duration::from_secs(3600);

/// A write made after the wake handle was made ends its wait at once, also one made before the wait began: the
/// watch queues it. The follower then reads it.
#[cfg(target_os = "linux")]
#[test]
fn a_wake_handle_returns_for_a_write_made_before_its_wait() {
    let dir = scratch("follow-wake-handle");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    send(&senders[0], 0, 0);
    mux.flush().unwrap();
    let options = FollowOptions {
        poll: AN_HOUR,
        ..FollowOptions::default()
    };
    let mut f = ChainFollower::new(&dir, options).unwrap();
    let mut seen = Seen::default();
    seen.drain(&mut f);
    let wake = f.wake();
    assert!(wake.watches());
    assert_eq!(wake.watches(), f.is_woken());

    send(&senders[0], 0, 1);
    mux.flush().unwrap();
    wake.wait(AN_HOUR);
    seen.drain(&mut f);
    assert_eq!(seen.end_of(0), 100);
    drop(senders);
    mux.close().unwrap();
}

/// The inotify watches this process holds on directory `dir`, by the kernel's list of each descriptor's.
#[cfg(target_os = "linux")]
fn watches_of(dir: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;

    let ino = format!("ino:{:x}", std::fs::metadata(dir).unwrap().ino());
    let of_fd = |e: std::fs::DirEntry| {
        // a descriptor another test closed meanwhile lists nothing
        let info = std::fs::read_to_string(e.path()).unwrap_or_default();
        let lines = info.lines().filter(|l| l.starts_with("inotify "));
        lines
            .filter(|l| l.split(' ').any(|word| word == ino))
            .count()
    };
    let fds = std::fs::read_dir("/proc/self/fdinfo").unwrap();
    fds.map(|e| of_fd(e.unwrap())).sum()
}

/// A follower only read with `try_next` watches nothing, however many there are; the first wait makes its one watch,
/// and a wake handle has one of its own.
#[cfg(target_os = "linux")]
#[test]
fn a_follower_watches_its_files_from_the_first_wait_on() {
    let dir = scratch("follow-lazy-watch");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    send(&senders[0], 0, 0);
    mux.flush().unwrap();
    let options = FollowOptions {
        poll: POLL,
        ..FollowOptions::default()
    };
    let mut followers: Vec<_> = (0..8)
        .map(|_| ChainFollower::new(&dir, options).unwrap())
        .collect();
    for f in &mut followers {
        let mut seen = Seen::default();
        seen.drain(f);
        assert_eq!(seen.end_of(0), 50);
    }
    assert_eq!(watches_of(&dir), 0, "nothing waited");

    let f = &mut followers[0];
    assert!(f.wait_next_for(POLL).unwrap().is_none());
    assert_eq!(watches_of(&dir), 1);
    assert!(f.wait_next_for(POLL).unwrap().is_none());
    assert_eq!(watches_of(&dir), 1, "the next wait takes the same watch");

    let wake = f.wake();
    assert_eq!(watches_of(&dir), 2);
    drop((wake, followers));
    assert_eq!(watches_of(&dir), 0);
    drop(senders);
    mux.close().unwrap();
}

/// A thread waits on the wake handle while the follower is shared behind a lock: it waits without the lock, so
/// another thread takes the lock while nothing is written, and the reader reads each write and ends at the close.
#[cfg(target_os = "linux")]
#[test]
fn a_wake_handle_waits_without_the_follower_held() {
    use std::sync::{Arc, Mutex};

    let dir = scratch("follow-wake-shared");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let options = FollowOptions {
        poll: AN_HOUR,
        ..FollowOptions::default()
    };
    let follower = Arc::new(Mutex::new(ChainFollower::new(&dir, options).unwrap()));
    let wake = follower.lock().unwrap().wake();
    let theirs = follower.clone();
    let reader = std::thread::spawn(move || {
        let mut seen = Seen::default();
        loop {
            {
                let mut f = theirs.lock().unwrap();
                seen.drain(&mut f);
                if f.is_closed() {
                    return seen;
                }
            }
            wake.wait(AN_HOUR);
        }
    });
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
        mux.flush().unwrap();
        // nothing is written until the lock is had: a reader holding it across its wait would hang this
        drop(follower.lock().unwrap());
    }
    drop(senders);
    mux.close().unwrap();
    let seen = reader.join().unwrap();
    assert_eq!(
        (0..TRACKS).map(|t| seen.end_of(t)).collect::<Vec<_>>(),
        [300; 3]
    );
    seen.is_chain_of(&dir);
}

/// A follower started at the end hands out only what is written later, with the definitions already held; one
/// started at the newest piece begins with that piece's head.
#[test]
fn a_follower_starts_at_the_end_or_the_newest_piece() {
    let dir = scratch("follow-start");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..3 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    mux.flush().unwrap();

    let at_end = FollowOptions {
        start: FollowStart::End,
        ..FollowOptions::default()
    };
    let mut end = ChainFollower::new(&dir, at_end).unwrap();
    assert!(end.try_next().unwrap().is_none());
    assert_eq!(end.definitions().tracks().count(), TRACKS as usize);
    let newest = FollowOptions {
        start: FollowStart::Newest,
        ..FollowOptions::default()
    };
    let mut new = ChainFollower::new(&dir, newest).unwrap();
    let first = new.try_next().unwrap().unwrap();
    assert_eq!(first.block.block().kind, BlockKind::PieceHead);
    assert!(first.piece >= 2);

    send(&senders[0], 0, 3);
    mux.flush().unwrap();
    let mut seen = Seen::default();
    seen.drain(&mut end);
    assert_eq!(&seen.chunks[&chunk_id(0)], &[(150, 50)]);
    assert_eq!(seen.chunks.len(), 1);
    drop(senders);
    mux.close().unwrap();
}

/// Drain `first`, a follower from the first block, and `later`, one started at byte `at`: `later` hands out what
/// `first` hands out from `at` on, some of it, and holds the same definitions and owner.
fn same_past(first: &mut ChainFollower, later: &mut ChainFollower, at: u64) {
    let (mut all, mut on) = (Seen::default(), Seen::default());
    all.drain(first);
    on.drain(later);
    let past: Vec<(u64, &[u8])> = all
        .blocks
        .iter()
        .filter(|f| f.offset >= at)
        .map(|f| (f.offset, f.block.bytes()))
        .collect();
    let got: Vec<(u64, &[u8])> = on
        .blocks
        .iter()
        .map(|f| (f.offset, f.block.bytes()))
        .collect();
    assert_ne!(got.len(), 0, "blocks after the start");
    assert_eq!(got, past);
    let defs = |f: &ChainFollower| -> Vec<(ww_tape::Slot, Vec<u8>)> {
        f.definitions()
            .definitions()
            .map(|(s, d)| (*s, d.to_vec()))
            .collect()
    };
    assert_eq!(defs(later), defs(first));
    assert_eq!(later.owner(), first.owner());
}

/// A follower started right after a piece's newest checkpoint, as a reader of the piece found it, hands out what a
/// follower from the first block hands out past that point, the writer writing on, and holds the same definitions.
#[test]
fn a_follower_from_a_checkpoint_reads_on_as_one_from_the_first_block() {
    let dir = scratch("follow-checkpoint");
    let mut opts = options(1_000_000);
    opts.writer.index.bytes = exact_units::Bytes::new(2048);
    let mux = ww_tape_fs::mux::create(&dir, OWNER, 0, &[], opts, MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..30 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    mux.flush().unwrap();

    let bytes = std::fs::read(dir.join(ww_tape_fs::piece_name(0))).unwrap();
    let reader = ww_tape::TapeReader::open(&bytes[..]).unwrap();
    let from = FollowFrom::checkpoint(&reader, 0, 0)
        .unwrap()
        .expect("a piece found by its checkpoints");
    let at = from.offset();
    assert!(at > 0, "a checkpoint after the piece's head: {at}");
    assert!(at < bytes.len() as u64, "blocks after the checkpoint: {at}");
    let mut later = ChainFollower::from_checkpoint(&dir, FollowOptions::default(), from).unwrap();
    let mut first = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    same_past(&mut first, &mut later, at);
    for (t, s) in senders.iter().enumerate() {
        send(s, t as u64, 30);
    }
    drop(senders);
    mux.close().unwrap();
    // the rest, to the close
    let (mut all, mut on) = (Seen::default(), Seen::default());
    all.drain(&mut first);
    on.drain(&mut later);
    let got: Vec<(u64, &[u8])> = on
        .blocks
        .iter()
        .map(|f| (f.offset, f.block.bytes()))
        .collect();
    let want: Vec<(u64, &[u8])> = all
        .blocks
        .iter()
        .map(|f| (f.offset, f.block.bytes()))
        .collect();
    assert_eq!(got, want);
    assert!(
        later.is_closed(),
        "the follower from the checkpoint read the close"
    );
    assert!(
        first.is_closed(),
        "the follower from the first block read the close"
    );
}

/// A follower of a chain in one file started right after a closed piece, as a reader found its tail, reads on as one
/// from the first block: the next piece from its head, the writer writing on, to the final close.
#[test]
fn a_follower_after_a_close_reads_on_as_one_from_the_first_block() {
    let file = scratch("follow-after-close").join("chain.wwt");
    let mut opts = options(3);
    opts.tapes = PieceTapes::One;
    let mux = ww_tape_fs::mux::create(&file, OWNER, 0, &[], opts, MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    mux.flush().unwrap();

    let bytes = std::fs::read(&file).unwrap();
    let reader = ww_tape::TapeReader::open(&bytes[..]).unwrap();
    let pieces = reader.pieces();
    assert!(pieces.len() > 3, "a cut every 3 chunks: {}", pieces.len());
    let closed: Vec<usize> = (0..pieces.len())
        .filter(|i| reader.after_close(*i).unwrap().is_some())
        .collect();
    assert!(
        closed.len() > 2,
        "closed pieces found by their tails: {closed:?}"
    );
    for i in &closed {
        let at = reader.after_close(*i).unwrap().unwrap().offset();
        assert_eq!(
            Some(at),
            pieces.get(i + 1).map(|p| p.start),
            "piece {i}: the next starts at its close's end"
        );
    }
    let i = *closed.last().unwrap();
    let from = FollowFrom::after_close(&reader, i)
        .unwrap()
        .expect("a piece with its tail");
    let at = from.offset();
    let one = FollowOptions {
        tapes: PieceTapes::One,
        ..FollowOptions::default()
    };
    let mut later = ChainFollower::from_checkpoint(&file, one, from).unwrap();
    let mut first = ChainFollower::new(&file, one).unwrap();
    same_past(&mut first, &mut later, at);
    for (t, s) in senders.iter().enumerate() {
        send(s, t as u64, 6);
    }
    drop(senders);
    mux.close().unwrap();
    same_past(&mut first, &mut later, 0);
    assert!(
        later.is_closed(),
        "the follower after the close read the final close"
    );

    let bytes = std::fs::read(&file).unwrap();
    let reader = ww_tape::TapeReader::open(&bytes[..]).unwrap();
    let last = reader.pieces().len() - 1;
    let from = FollowFrom::after_close(&reader, last)
        .unwrap()
        .expect("the final close with its tail");
    assert_eq!(
        from.offset(),
        bytes.len() as u64,
        "nothing after the final close"
    );
    let mut done = ChainFollower::from_checkpoint(&file, one, from).unwrap();
    assert!(
        done.try_next().unwrap().is_none(),
        "nothing to read after the final close"
    );
    assert!(
        done.is_closed(),
        "a follower after the final close knows the chain closed"
    );
    assert_eq!(done.owner(), first.owner());
}

/// A track follower gives the track's events decoded, in item order, and a jump in item numbers as items lost.
#[test]
fn a_track_follower_gives_events_and_lost_items() {
    let dir = scratch("follow-track");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(0), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in [0, 1, 3] {
        send(&senders[1], 1, k);
        send(&senders[0], 0, k);
    }
    drop(senders);
    mux.close().unwrap();

    let chain = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let mut track = chain.track(chunk_id(1));
    let mut items = Vec::new();
    while let Some(i) = track.wait_next().unwrap() {
        items.push(i);
    }
    let lost = TrackItem::Lost {
        first: ItemNum::new(100),
        count: 50,
    };
    assert_eq!(items.len(), 151);
    assert_eq!(items[100], lost);
    for (n, i) in items.iter().filter(|i| **i != lost).enumerate() {
        let item = if n < 100 { n } else { n + 50 } as u64;
        let start = item as i64 * 10 + 1;
        let want = TrackItem::Event {
            item: ItemNum::new(item),
            start,
            end: start,
            flags: 0,
            payload: item.to_le_bytes().to_vec(),
        };
        assert_eq!(*i, want);
    }
}

/// In a chain two owners write, a track follower of one owner passes over the chunks of the other owner's track of
/// the same id; one of the piece's own owner takes the tracks defined with an owner of all zeros; one of any owner
/// takes chunks of both.
#[test]
fn a_track_follower_of_an_owner_skips_another_owners_chunks() {
    const RUN: OwnerId = OwnerId([0xa1; 32]);
    let dir = scratch("follow-owner");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(2), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    let Describe::Track(t) = crate::definitions::track(2, crate::definitions::CLOCK) else {
        unreachable!("track() gives a track")
    };
    let mut spec = t.spec();
    spec.owner = RUN.0;
    let run_track = mux.define_track(spec).unwrap();
    assert_ne!(
        run_track, t.number,
        "another owner's track of the same id has a number of its own"
    );
    let run = mux.chunks(run_track).unwrap();
    for k in 0..4 {
        send(&senders[1], 1, k);
        let (mut head, columns) = events_chunk(1, k + 10);
        head.track_number = run_track;
        run.send(head, columns).unwrap();
    }
    drop((senders, run));
    mux.close().unwrap();

    let firsts = |mut track: ww_tape_fs::follow::TrackFollower| {
        let mut out = Vec::new();
        while let Some(i) = track.wait_next().unwrap() {
            if let TrackItem::Event { item, .. } = i {
                out.push(item.get());
            }
        }
        out
    };
    let follow = || ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let own = firsts(follow().track_of(chunk_id(1), OWNER));
    assert_eq!(own, (0..200).collect::<Vec<u64>>());
    let theirs = firsts(follow().track_of(chunk_id(1), RUN));
    assert_eq!(theirs, (500..700).collect::<Vec<u64>>());
    let none = firsts(follow().track_of(chunk_id(1), OwnerId([0xb2; 32])));
    assert!(none.is_empty(), "no chunk of a third owner");
    let any = firsts(follow().track(chunk_id(1)));
    // one numbering over both owners' chunks: those behind the items given are passed over
    assert!(
        any.contains(&0),
        "a follower of any owner takes the piece owner's chunks"
    );
    assert!(
        any.contains(&500),
        "a follower of any owner takes the other owner's chunks"
    );
}

/// A track follower of a series track gives its chunks' samples and flag runs as a reader of the closed file decodes
/// them; a chain of one file, aligned for its payloads.
#[test]
fn a_track_follower_gives_series_samples() {
    let dir = scratch("follow-series");
    let path = dir.join("series.wwt");
    crate::series::write(&path);
    let want = crate::series::read(&std::fs::read(&path).unwrap());

    let one = FollowOptions {
        tapes: PieceTapes::One,
        ..FollowOptions::default()
    };
    let chain = ChainFollower::new(&path, one).unwrap();
    let mut track = chain.track(crate::series::series_id());
    let mut got = Vec::new();
    while let Some(i) = track.wait_next().unwrap() {
        let TrackItem::Samples(s) = i else {
            panic!("a series track gives samples: {i:?}");
        };
        let runs = s.flag_runs().unwrap();
        let flags: Vec<u32> = (0..s.count).map(|i| runs.flags_at(i)).collect();
        got.push((s.first.get(), s.decode::<i32>().unwrap(), flags));
    }
    let want: Vec<(u64, Vec<i32>, Vec<u32>)> = want
        .chunks
        .into_iter()
        .zip(want.flags)
        .map(|((h, s), f)| (h.first_item.get(), s, f))
        .collect();
    assert!(
        want.iter().any(|(_, _, f)| f.iter().any(|w| *w != 0)),
        "flagged samples"
    );
    assert_eq!(got, want);
}

/// Items skipped before a chunk that doesn't decode are told as lost once: the next chunk tells of that chunk's only.
#[test]
fn a_gap_before_a_chunk_that_does_not_decode_is_told_once() {
    let dir = scratch("follow-gap-undecoded");
    let path = dir.join("series.wwt");
    crate::series::write(&path);
    let one = FollowOptions {
        tapes: PieceTapes::One,
        ..FollowOptions::default()
    };
    let mut chain = ChainFollower::new(&path, one).unwrap();
    let id = crate::series::series_id();
    let mut chunks = Vec::new();
    while let Some(f) = chain.try_next().unwrap() {
        let head = f.block.block().chunk().map(|c| c.head());
        if let Some(h) = head.filter(|h| h.track_id == id && h.level == 0) {
            chunks.push((h.first_item, f.block));
        }
    }
    let defs = chain.definitions();
    let (mut items, mut out) = (TrackItems::new(id), std::collections::VecDeque::new());
    items.take(&chunks[0].1, defs, &mut out).unwrap();
    out.clear();
    // the samples of a track whose definition isn't held have no shape
    let none = ww_tape::Definitions::new();
    items.take(&chunks[2].1, &none, &mut out).unwrap_err();
    items.take(&chunks[3].1, defs, &mut out).unwrap();
    let lost = |k: usize| TrackItem::Lost {
        first: chunks[k].0,
        count: chunks[k].0.offset_to(chunks[k + 1].0).unwrap(),
    };
    assert_eq!(out.len(), 3);
    assert_eq!((&out[0], &out[1]), (&lost(1), &lost(2)));
}

/// Two chains, one per writer, merged by time: every item once, in time order, and none before both chains show
/// they hold nothing older (the bound: the slower chain's newest time).
#[test]
fn two_chains_merge_by_time() {
    let dirs = [scratch("follow-merge-a"), scratch("follow-merge-b")];
    for (i, dir) in dirs.iter().enumerate() {
        let mux =
            ww_tape_fs::mux::create(dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
        let senders = define(&mux);
        for k in 0..5 {
            send(&senders[i], i as u64, k);
        }
        drop(senders);
        mux.close().unwrap();
    }
    let now = Instant::now();
    let mut merge = TimeMerge::new(None);
    let mut tracks: Vec<_> = dirs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            merge.add_source(now);
            ChainFollower::new(d, FollowOptions::default())
                .unwrap()
                .track(chunk_id(i as u64))
        })
        .collect();

    // chain a alone: nothing is given while b holds back the bound
    let first = tracks[0].wait_next().unwrap().unwrap();
    let TrackItem::Event { start, .. } = first else {
        panic!("{first:?}")
    };
    merge.push(0, i128::from(start), first, now);
    assert!(merge.pop(now).is_none());
    assert_eq!(merge.bound(now), None);

    let mut out = Vec::new();
    let mut open = [true, true];
    while open.iter().any(|o| *o) {
        for (s, t) in tracks.iter_mut().enumerate() {
            match t.try_next().unwrap() {
                Some(i @ TrackItem::Event { start, .. }) => {
                    merge.push(s, i128::from(start), i, now);
                }
                Some(i) => panic!("{i:?}"),
                None if t.chain().is_closed() && open[s] => {
                    open[s] = false;
                    merge.mark(s, i128::MAX, now);
                }
                None => {}
            }
        }
        while let Some(m) = merge.pop(now) {
            assert!(!m.late);
            out.push((m.source, m.time));
        }
    }
    let want: Vec<(usize, i128)> = (0..250)
        .flat_map(|i| [(0, i * 10), (1, i * 10 + 1)])
        .collect();
    assert_eq!(out, want);
    assert_eq!(merge.waiting(), 0);
}

/// [TrackItems] picks its track out of blocks a caller has, apart from a follower, from a tick on.
#[test]
fn track_items_pick_their_track_from_a_tick() {
    let dir = scratch("follow-items");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(0), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in [0, 1] {
        send(&senders[2], 2, k);
        send(&senders[0], 0, k);
    }
    drop(senders);
    mux.close().unwrap();
    let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    let mut items = TrackItems::new(chunk_id(2)).from_tick(52);
    let mut out = VecDeque::new();
    while let Some(b) = f.try_next().unwrap() {
        items.take(&b.block, f.definitions(), &mut out).unwrap();
    }
    assert_eq!(items.next_item(), Some(ItemNum::new(100)));
    let starts: Vec<i64> = out
        .iter()
        .map(|i| match i {
            TrackItem::Event { start, .. } => *start,
            i => panic!("{i:?}"),
        })
        .collect();
    let want: Vec<i64> = (5..100).map(|i| i * 10 + 2).collect();
    assert_eq!(starts, want);
}

#[test]
fn a_follower_passes_over_a_next_piece_trimmed_before_it_got_there() {
    let dir = scratch("follow-trimmed");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
    let files = ww_tape_fs::chain::piece_files(&dir).unwrap();
    assert!(files.len() >= 4, "{files:?}");

    // the follower has read piece 0 to its end and waits for piece 1, not made yet
    let lagging = scratch("follow-trimmed-lagging");
    std::fs::create_dir_all(&lagging).unwrap();
    let copy = |f: &ww_tape_fs::chain::PieceFile| {
        std::fs::copy(&f.path, lagging.join(f.path.file_name().unwrap())).unwrap();
    };
    copy(&files[0]);
    let mut follower = ChainFollower::new(&lagging, FollowOptions::default()).unwrap();
    while follower.try_next().unwrap().is_some() {}
    assert!(!follower.is_closed());
    // pieces 1 and 2 made and trimmed with piece 0 before it looks again
    for f in &files[3..] {
        copy(f);
    }
    std::fs::remove_file(lagging.join(files[0].path.file_name().unwrap())).unwrap();

    let next = follower
        .try_next()
        .unwrap()
        .expect("the walk goes on at piece 3");
    assert_eq!(next.block.block().kind, BlockKind::PieceHead);
    assert_eq!(next.piece, 3);
    while follower.try_next().unwrap().is_some() {}
    assert!(follower.is_closed(), "read to the last piece's close");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&lagging).unwrap();
}
