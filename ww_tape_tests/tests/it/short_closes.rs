//! Closes that hold the rows changed since an earlier one (FMT-29) and closes that leave their bytes to the OS
//! (WRITE-23): what an append adds and an open reads of a piece of many tracks closed again and again, a damaged close
//! under a short one, a crash inside an append, and a piece an earlier release closed.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ww_tape::piece::{Close, SHORT_CLOSE_VERSION, TrackRange};
use ww_tape::{
    BlockKind, BlockWriter, ByteSource, ChainOptions, ClockNum, ClockTime, CloseSync, Definitions,
    MemPieces, MemSink, OwnerId, PieceChain, PieceTapes, TapeReader, TapeSink, TapeWriter,
    TrackNum, WriterOptions,
};

use crate::clock::Syncs;
use crate::definitions::{CLOCK, clock, hold, track};
use crate::reclose::{close, closes};
use crate::reopened::{begin, options, reopen};

/// Tracks of the tests' piece: the rows of a full close take more than one 4 KiB page.
const TRACKS: u32 = 40;

pub(crate) fn defs() -> Definitions {
    let mut d = Definitions::new();
    let batch: Vec<_> = std::iter::once(clock(CLOCK))
        .chain((1..=TRACKS).map(|n| track(n, CLOCK)))
        .collect();
    hold(&mut d, &batch).unwrap();
    d
}

/// Write one record at `tick` on track `t`.
fn record<S: TapeSink>(w: &mut TapeWriter<S>, defs: &Definitions, t: u32, tick: i64) {
    let mut buf = [0u8; 256];
    let c = ClockNum::new(CLOCK);
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, w.next_id(), &[c]).unwrap();
    b.push(TrackNum::new(t), ClockTime::new(c, tick), &[&[7; 30]])
        .unwrap();
    let len = b.finish();
    w.write_block(defs, &buf[..len]).unwrap();
}

/// A closed piece with a record on every track.
fn first(defs: &Definitions) -> Vec<u8> {
    let mut w = begin();
    for t in 1..=TRACKS {
        record(&mut w, defs, t, 0);
    }
    close(w)
}

/// `bytes` with a record on track `t` appended, closed again.
fn appended(bytes: &[u8], defs: &Definitions, t: u32, tick: i64) -> Vec<u8> {
    let mut w = reopen(bytes);
    record(&mut w, defs, t, tick);
    close(w)
}

/// [first] with `n` appends, each a record on the next track.
pub(crate) fn closed_again(defs: &Definitions, n: u32) -> Vec<u8> {
    (0..n).fold(first(defs), |bytes, k| {
        appended(&bytes, defs, k % TRACKS + 1, i64::from(k) + 1)
    })
}

/// The close in force of the one piece of `bytes` and the row of each track.
fn in_force(bytes: &[u8]) -> (Close, Vec<TrackRange>) {
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1);
    assert!(!r.pieces()[0].rows_lost);
    r.pieces()[0].close.clone().expect("a close in force")
}

/// The records each track's row counts, by track number.
fn records_of(rows: &[TrackRange]) -> Vec<(u32, u64)> {
    let mut out: Vec<_> = rows
        .iter()
        .map(|r| (r.track_number.get(), r.records))
        .collect();
    out.sort_unstable();
    out
}

/// An append to a piece of many tracks adds one page, whatever came before it, and the rows of all tracks read.
#[test]
fn an_append_adds_as_much_after_many_closes_as_after_one() {
    let defs = defs();
    let mut bytes = first(&defs);
    assert_eq!(in_force(&bytes).0.short, None, "the first close is full");
    let mut added = vec![];
    for k in 0..2 * TRACKS {
        let next = appended(&bytes, &defs, k % TRACKS + 1, i64::from(k) + 1);
        assert_eq!(next[..bytes.len()], bytes[..], "no byte before moves");
        added.push(next.len() - bytes.len());
        bytes = next;
        let (close, rows) = in_force(&bytes);
        assert_eq!(
            close.short.map(|s| (s.number, s.tracks)),
            Some((k + 1, TRACKS))
        );
        let want: Vec<_> = (1..=TRACKS)
            .map(|t| {
                (
                    t,
                    1 + u64::from(k / TRACKS) + u64::from(k % TRACKS >= t - 1),
                )
            })
            .collect();
        assert_eq!(records_of(&rows), want, "after append {k}");
    }
    // the copies of the definitions come due in the first appends
    let later = &added[4..];
    assert!(later.iter().all(|n| *n == 4096), "bytes added: {added:?}");
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(r.closes(0).unwrap().len() as u32, 2 * TRACKS + 1);
}

/// Bytes that count the reads made of them.
struct Counted<'a>(&'a [u8], Cell<u32>);

impl ByteSource for Counted<'_> {
    type Error = ww_tape::reader::OutOfRange;

    fn size(&self) -> Result<u64, Self::Error> {
        self.0.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.1.set(self.1.get() + 1);
        self.0.read_at(offset, buf)
    }
}

/// An open after close `n` reads as many closes as the hexadecimal digits of `n` add up to, never all of them.
#[test]
fn an_open_reads_few_closes_of_many() {
    let defs = defs();
    let opened = |bytes: &[u8]| {
        let src = Counted(bytes, Cell::new(0));
        let r = TapeReader::open(&src).unwrap();
        assert!(!r.pieces()[0].rows_lost);
        src.1.get()
    };
    let mut bytes = first(&defs);
    let full = opened(&bytes);
    for n in 1..=290u32 {
        bytes = appended(&bytes, &defs, n % TRACKS + 1, i64::from(n));
        if ![1, 15, 16, 17, 255, 256, 290].contains(&n) {
            continue;
        }
        let digits: u32 = (0..8).map(|d| (n >> (4 * d)) & 15).sum();
        let more = opened(&bytes) - full;
        // a block is read by its header, then whole
        assert!(
            more <= 2 * digits,
            "close {n}: {more} reads for {digits} closes"
        );
    }
}

/// A piece is cut by a full close, so the next piece's writer and a reader of the chain need no walk.
#[test]
fn a_cut_after_short_closes_is_full() {
    let defs = defs();
    let mem = MemPieces::new();
    let options = ChainOptions {
        tapes: PieceTapes::Each,
        writer: options(),
        ..ChainOptions::default()
    };
    let owner = OwnerId([5; 32]);
    let mut chain = PieceChain::create_on(mem.clone(), owner, 0, &[], options.clone()).unwrap();
    for t in 1..=TRACKS {
        chain.record(&defs, t, 0);
    }
    chain.close().unwrap();
    for tick in 1..4 {
        let (mut chain, _) = PieceChain::resume_on(mem.clone(), owner, 0, options.clone()).unwrap();
        chain.record(&defs, 3, tick);
        if tick == 3 {
            chain.cut_now(&defs).unwrap();
        }
        chain.close().unwrap();
    }
    let cut = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    let (close, rows) = in_force(&cut);
    assert!(close.next.is_some());
    assert_eq!(close.short, None);
    assert_eq!(rows.len() as u32, TRACKS);
    let all = closes(&cut);
    assert!(all[1].1.short.is_some() && all[2].1.short.is_some());
}

/// One record at `tick` on track `t`, written through a chain.
trait WriteRecord {
    fn record(&mut self, defs: &Definitions, t: u32, tick: i64);
}

impl WriteRecord for PieceChain<MemPieces> {
    fn record(&mut self, defs: &Definitions, t: u32, tick: i64) {
        let mut buf = [0u8; 256];
        let c = ClockNum::new(CLOCK);
        let id = self.writer().unwrap().next_id();
        let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id, &[c]).unwrap();
        b.push(TrackNum::new(t), ClockTime::new(c, tick), &[&[7; 30]])
            .unwrap();
        let len = b.finish();
        self.write_block(defs, &buf[..len]).unwrap();
    }
}

/// A close under the one in force that doesn't read: the reader says that rows are missing and still reads the blocks,
/// and verify finds the damage.
#[test]
fn a_damaged_close_under_a_short_one_is_told() {
    let defs = defs();
    let mut bytes = closed_again(&defs, 3);
    let full = usize::try_from(closes(&bytes)[0].0).unwrap();
    bytes[full + 300] ^= 1;
    let r = TapeReader::open(&bytes[..]).unwrap();
    let p = &r.pieces()[0];
    assert!(p.rows_lost && p.is_closed());
    let (close, rows) = p.close.as_ref().unwrap();
    assert!(close.short.is_some_and(|s| s.tracks as usize > rows.len()));
    let records = r
        .entries(0)
        .unwrap()
        .iter()
        .filter(|e| e.kind == BlockKind::Records)
        .count();
    assert!(records >= TRACKS as usize + 3, "{records} listed");
    assert!(!r.verify(0).unwrap().holds);
}

/// An append under short closes cut at any byte: the close before is in force with every row, and a resume given the
/// lost record ends with the bytes of the append without the crash.
#[test]
fn an_append_cut_anywhere_keeps_the_short_close_before() {
    let defs = defs();
    let old = closed_again(&defs, 2);
    let new = appended(&old, &defs, 7, 9);
    assert!(in_force(&new).0.short.is_some());
    let rows = in_force(&old).1;
    for cut in (old.len()..new.len()).step_by(37) {
        let torn = &new[..cut];
        assert_eq!(in_force(torn).1, rows, "cut at {cut}");
        let mut w = reopen(torn);
        let kept = w.sink().tape().to_vec().unwrap();
        let had = crate::reclose::ticks(&kept).contains(&9);
        if !had {
            record(&mut w, &defs, 7, 9);
        }
        assert!(close(w) == new, "cut at {cut}");
    }
}

/// The piece release 0.32.0 closed three times: the file and how it was written, [first] and two appends.
pub(crate) fn kept() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/data_v2/v0.32.0/appended.wwt")
}

/// A piece an earlier release closed again and again, full each time, reads whole and is written on with a short close.
#[test]
fn a_piece_of_0_32_0_is_read_and_written_on() {
    let defs = defs();
    let old = std::fs::read(kept()).unwrap();
    let all = closes(&old);
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|c| c.1.short.is_none()));
    assert!(TapeReader::open(&old[..]).unwrap().verify(0).unwrap().holds);
    let want = in_force(&closed_again(&defs, 2)).1;
    assert_eq!(records_of(&in_force(&old).1), records_of(&want));
    let new = appended(&old, &defs, 3, 3);
    assert_eq!(new[..old.len()], old[..]);
    let (close, rows) = in_force(&new);
    let short = close.short.expect("a short close goes on from a full one");
    assert_eq!((short.number, short.base), (1, all[2].0));
    assert_eq!(rows.len() as u32, TRACKS);
    assert!(TapeReader::open(&new[..]).unwrap().verify(0).unwrap().holds);
}

/// The version byte is what keeps an earlier reader from taking a short close's rows for all of them.
///
/// The writer makes no copies: the golden pins short closes, and where copies lie is no format. `first_copy.rs` pins that
/// by its rule.
#[test]
fn golden_short_closes() {
    let never = exact_units::Bytes::new(u64::MAX);
    let near = ww_tape::NearPolicy {
        copy_first: never,
        copy_spacing: never,
        ..ww_tape::NearPolicy::default()
    };
    let defs = defs();
    let mut w = begin();
    w.set_near_policy(near);
    for t in 1..=TRACKS {
        record(&mut w, &defs, t, 0);
    }
    let bytes = (1..=2).fold(close(w), |bytes, t| {
        let mut sink = MemSink::new();
        sink.write_all(&bytes).unwrap();
        let options = WriterOptions { near, ..options() };
        let mut w = TapeWriter::resume_on(sink, options).unwrap().0;
        record(&mut w, &defs, t, i64::from(t));
        close(w)
    });
    for (at, close) in closes(&bytes) {
        let version = bytes[usize::try_from(at).unwrap() + 4];
        let want = close
            .short
            .map_or(ww_tape::VERSION, |_| SHORT_CLOSE_VERSION);
        assert_eq!(version, want);
    }
    crate::reclose::golden(&bytes, "short-closes-no-copies");
}

/// The golden of 0.35.0, its first copies 4 KiB from the start of the first record's block, reads whole and gives what a
/// piece written now gives.
#[test]
fn the_golden_of_0_35_0_reads_whole() {
    let path = crate::reclose::golden_dir().join("v2-w2.1-short-closes.hex");
    let text = std::fs::read_to_string(path).unwrap();
    let old = ww_tape_golden::blocks(&text, b"");
    let r = TapeReader::open(&old[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    let now = closed_again(&defs(), 2);
    assert_ne!(old, now, "the copies lie elsewhere now");
    let given = |bytes: &[u8]| {
        let r = TapeReader::open(bytes).unwrap();
        let at = r.definitions_at(0, u64::MAX).unwrap();
        assert!(at.is_whole());
        // the producer names the wire revision of the version that wrote it
        let items: Vec<_> = (at.items.into_iter())
            .filter(|(s, _)| *s != ww_tape::Slot::Producer)
            .map(|(s, k)| (s, k.item))
            .collect();
        (items, records_of(&in_force(bytes).1))
    };
    assert_eq!(given(&old), given(&now));
}

/// A writer on a sink that counts its syncs, and the count.
fn counting(close_sync: CloseSync) -> (TapeWriter<Syncs>, Arc<AtomicU64>) {
    let syncs = Arc::new(AtomicU64::new(0));
    let sink = Syncs(MemSink::new(), Arc::clone(&syncs));
    let mut w = TapeWriter::create_on(sink, options().sync);
    w.set_close_sync(close_sync);
    assert_eq!(w.options().close_sync, close_sync);
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    (w, syncs)
}

/// A close syncs twice unless told to leave its bytes to the OS; the bytes are the same, and a sync asked for still
/// reaches the disk.
#[test]
fn a_close_left_to_the_os_syncs_nothing() {
    let defs = defs();
    let mut tapes = vec![];
    for (close_sync, want) in [(CloseSync::Synced, 2), (CloseSync::LeftToOs, 0)] {
        let (mut w, syncs) = counting(close_sync);
        record(&mut w, &defs, 1, 0);
        let tape = w.sink().0.tape();
        w.close().unwrap();
        assert_eq!(syncs.load(Ordering::SeqCst), want, "{close_sync:?}");
        tapes.push(tape.to_vec().unwrap());
    }
    assert!(tapes[0] == tapes[1]);
    let (mut w, syncs) = counting(CloseSync::LeftToOs);
    record(&mut w, &defs, 1, 0);
    w.sync().unwrap();
    w.close().unwrap();
    assert_eq!(syncs.load(Ordering::SeqCst), 1);
}

/// A writer that goes on after its close, and the default, wait for the disk.
#[test]
fn an_end_written_on_from_is_synced() {
    assert_eq!(WriterOptions::default().close_sync, CloseSync::Synced);
    let (mut w, syncs) = counting(CloseSync::LeftToOs);
    record(&mut w, &defs(), 1, 0);
    let (w, _) = w.close_and_go_on().unwrap();
    assert_eq!(syncs.load(Ordering::SeqCst), 2);
    w.close().unwrap();
}

/// A page of the last append lost under a whole tail: the piece taken by its blocks holds every append before it.
#[test]
fn a_walked_piece_holds_what_lies_before_a_hole() {
    const PAGE: usize = 4096;
    let d = defs();
    let before = closed_again(&d, 5);
    let mut w = reopen(&before);
    for t in 1..=TRACKS {
        record(&mut w, &d, t, 6);
    }
    let whole = close(w);
    let kept = TapeReader::open(&before[..]).unwrap().entries(0).unwrap();
    let mut r = TapeReader::open(&whole[..]).unwrap();
    let entries = r.entries(0).unwrap();
    r.walk_piece(0).unwrap();
    assert_eq!(
        r.pieces()[0].cut,
        None,
        "a whole piece is walked to its end"
    );
    assert!(entries.iter().all(|e| r.entries(0).unwrap().contains(e)));
    let mut unread = 0;
    for at in (before.len()..whole.len()).step_by(PAGE) {
        let mut holed = whole.clone();
        let end = (at + PAGE).min(holed.len());
        holed[at..end].fill(0);
        let mut r = TapeReader::open(&holed[..]).unwrap();
        r.entries(0).unwrap();
        unread += usize::from(r.index_loss(0).unwrap().is_some());
        r.walk_piece(0).unwrap();
        let got = r.entries(0).unwrap();
        assert!(kept.iter().all(|e| got.contains(e)), "a hole at {at}");
        let p = &r.pieces()[0];
        assert!(!p.rows_lost && p.close.is_some(), "a hole at {at}");
        assert_eq!(
            p.close,
            TapeReader::open(&before[..]).unwrap().pieces()[0].close
        );
    }
    assert!(unread > 0, "a hole in the index");
}

/// A piece whose head is lost closes full: its close states no ident, so a reader takes no row from the closes before.
#[test]
fn a_piece_that_lost_its_head_closes_with_every_row() {
    let defs = defs();
    let mut hurt = closed_again(&defs, 2);
    hurt[..ww_tape::HEADER_LEN].fill(0);
    // torn in the last tail: a resume walks the piece from its start
    hurt.truncate(hurt.len() - 10);
    let done = appended(&hurt, &defs, 3, 3);
    let (close, rows) = in_force(&done);
    assert_eq!((close.short, close.ident), (None, None));
    assert_eq!(rows.len() as u32, TRACKS);
}
