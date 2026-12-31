//! A closed piece with a damaged final index block, the newest or an older one: the blocks it listed are found as an
//! unclosed piece's are, and what a scan could not read is named (FMT-4).

use ww_tape::index::{IndexEntry, STATE_TRACK_ID};
use ww_tape::{
    Block, BlockKind, ByteSource, Layout, MemSink, Slot, TapeReader, TapeSink, TapeWriter,
    TrackNum, WriterOptions,
};

use crate::definitions::{Rig, begin_numbered, clock, define_all, numbers_of, state};
use crate::keyed_carry::boundaries;
use crate::pieces::{chunk, column};
use crate::reclose::{close, closes, write};

/// Bytes of a sector: what one fault of a drive costs.
const SECTOR: usize = 4096;

/// Writer options of `layout`, a checkpoint every few blocks when `checkpoints`, else none before the close.
fn options(layout: Layout, checkpoints: bool) -> WriterOptions {
    let mut o = WriterOptions {
        layout,
        ..crate::resume::options(0)
    };
    if !checkpoints {
        o.index = ww_tape::index::IndexPolicy::default();
    }
    o
}

/// Resume the piece `bytes`.
fn resume(bytes: &[u8], o: &WriterOptions) -> TapeWriter<MemSink> {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    TapeWriter::resume_on(sink, o.clone()).unwrap().0
}

/// Give `w` the chunks `k` of two tracks and records with their ticks.
fn fill(w: &mut TapeWriter<MemSink>, k: std::ops::Range<u64>) {
    for k in k {
        for t in 0..2 {
            let (h, c) = chunk(t, k);
            w.write_chunk(crate::definitions::base_defs(), &h, &column(&c))
                .unwrap();
        }
        let tick = i64::try_from(k).unwrap() * 10;
        write(w, tick..tick + 3);
    }
}

/// A piece closed `rounds` times, `n` chunks of each track and records before each close.
fn closed(o: &WriterOptions, rounds: u64, n: u64) -> Vec<u8> {
    let mut w = TapeWriter::create_on(MemSink::new(), o.sync);
    w.set_layout(o.layout).unwrap();
    w.set_producer(&o.producer);
    w.set_index_policy(o.index).unwrap();
    w.set_near_policy(o.near);
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    fill(&mut w, 0..n);
    let mut bytes = close(w);
    for r in 1..rounds {
        let mut w = resume(&bytes, o);
        fill(&mut w, r * n..(r + 1) * n);
        bytes = close(w);
    }
    assert_eq!(closes(&bytes).len(), usize::try_from(rounds).unwrap());
    bytes
}

/// Both layouts, with and without checkpoints between the closes.
fn shapes() -> Vec<WriterOptions> {
    let layouts = [Layout::UNALIGNED, Layout::UNALIGNED.on_sd_card()];
    layouts
        .into_iter()
        .flat_map(|l| [true, false].map(|c| options(l, c)))
        .collect()
}

/// The blocks of `bytes`: where each starts and ends, and its kind.
fn blocks(bytes: &[u8]) -> Vec<(usize, usize, BlockKind)> {
    boundaries(bytes)
        .windows(2)
        .map(|w| (w[0], w[1], Block::read(&bytes[w[0]..w[1]]).unwrap().kind))
        .collect()
}

/// Where each final index block of `bytes` lies, oldest first.
fn finals(bytes: &[u8]) -> Vec<(usize, usize)> {
    let all = blocks(bytes);
    closes(bytes)
        .iter()
        .map(|(_, c)| {
            let at = usize::try_from(c.final_index.unwrap()).unwrap();
            let b = all.iter().find(|b| b.0 == at).unwrap();
            (b.0, b.1)
        })
        .collect()
}

/// `bytes` with `at` zeroed.
fn zeroed(bytes: &[u8], at: std::ops::Range<usize>) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let end = at.end.min(out.len());
    out[at.start..end].fill(0);
    out
}

/// `entries` without their chunks' unit hashes, which a scan leaves to be read from the chunks.
fn unhashed(mut entries: Vec<IndexEntry>) -> Vec<IndexEntry> {
    for e in &mut entries {
        e.unit = ww_tape::UnitHash::NONE;
    }
    entries
}

/// Every lookup of `r` that reads the index gives what `whole` gives.
fn reads_as(r: &TapeReader<&[u8]>, whole: &TapeReader<&[u8]>, what: &str) {
    let entries = whole.entries(0).unwrap();
    let entries = unhashed(entries);
    let got = unhashed(r.entries(0).unwrap());
    for (a, b) in got.iter().zip(&entries) {
        assert_eq!(a, b, "{what}");
    }
    assert_eq!(got.len(), entries.len(), "{what}");
    let tracks: std::collections::BTreeSet<_> = entries.iter().map(|e| e.track_id).collect();
    for t in tracks {
        assert_eq!(
            unhashed(r.track_entries(0, t).unwrap()),
            unhashed(whole.track_entries(0, t).unwrap()),
            "{what}: track {t:?}"
        );
        let paged = |r: &TapeReader<&[u8]>| -> Vec<IndexEntry> {
            let pages = r.track_pages(0, t).unwrap();
            let mut all: Vec<_> = pages
                .iter()
                .flat_map(|p| r.page_entries(0, p).unwrap())
                .collect();
            all.sort_by_key(|e| (e.offset, e.list()));
            unhashed(all)
        };
        assert_eq!(paged(r), paged(whole), "{what}: pages of track {t:?}");
        assert!(r.series_stretches(0, t).is_ok(), "{what}");
    }
    let end = u64::MAX;
    assert_eq!(
        r.definitions_at(0, end).unwrap(),
        whole.definitions_at(0, end).unwrap(),
        "{what}"
    );
    assert_eq!(
        r.state_at(0, Slot::Producer, end).unwrap(),
        whole.state_at(0, Slot::Producer, end).unwrap(),
        "{what}"
    );
}

/// Any final index block damaged at any of its bytes: every lookup gives what the whole piece gives, and the reader
/// says which index block it did without.
#[test]
fn a_damaged_final_index_costs_no_block() {
    for o in shapes() {
        let bytes = closed(&o, 3, 12);
        let whole = TapeReader::open(&bytes[..]).unwrap();
        whole.entries(0).unwrap();
        assert!(whole.index_loss(0).unwrap().is_none(), "a sound piece");
        for (k, (from, to)) in finals(&bytes).into_iter().enumerate() {
            for at in (from..to).step_by(61) {
                let bad = zeroed(&bytes, at..(at + 64).min(to));
                if bad == bytes {
                    continue;
                }
                let what = format!("{:?}: index {k} zeroed at {}", o.layout, at - from);
                let r = TapeReader::open(&bad[..]).unwrap();
                assert!(r.pieces()[0].is_closed(), "{what}");
                assert!(r.index_loss(0).unwrap().is_none(), "nothing is read ahead");
                reads_as(&r, &whole, &what);
                let loss = r.index_loss(0).unwrap().expect("the damage was met");
                assert_eq!(loss.index_at, from as u64, "{what}");
                assert!(loss.is_whole(), "{what}: {:?}", loss.gaps);
                assert!(!r.verify(0).unwrap().holds, "{what}: verify says so");
            }
        }
    }
}

/// One entry damaged, met by a lookup of another list first or by the lookup of its page: every list reads whole.
#[test]
fn a_damaged_page_of_an_index_reads_by_a_scan() {
    let o = options(Layout::UNALIGNED, true);
    let bytes = closed(&o, 2, 40);
    let whole = TapeReader::open(&bytes[..]).unwrap();
    let mut met = 0;
    let tracks: std::collections::BTreeSet<_> = whole
        .entries(0)
        .unwrap()
        .iter()
        .map(|e| e.track_id)
        .collect();
    for t in tracks {
        for page in whole.track_pages(0, t).unwrap() {
            let (at, len) = page.span().unwrap();
            let mut bad = bytes.clone();
            bad[(at + len / 2) as usize] ^= 0x11;
            let r = TapeReader::open(&bad[..]).unwrap();
            assert!(
                r.track_pages(0, t).unwrap().contains(&page),
                "its row reads"
            );
            assert_eq!(
                unhashed(r.page_entries(0, &page).unwrap()),
                unhashed(whole.page_entries(0, &page).unwrap())
            );
            assert!(r.index_loss(0).unwrap().is_some());
            reads_as(&r, &whole, "a damaged page");
            met += 1;
        }
    }
    assert!(met > 6, "{met} pages");
}

/// Any one sector of a piece closed twice zeroed: the piece opens, and each of its blocks is listed or lies in the
/// lost sector, or in a stretch the reader names.
#[test]
fn any_lost_sector_costs_only_its_blocks() {
    for o in shapes() {
        let bytes = closed(&o, 2, 40);
        let all = blocks(&bytes);
        for sector in 0..bytes.len().div_ceil(SECTOR) {
            let hit = sector * SECTOR..(sector + 1) * SECTOR;
            let bad = zeroed(&bytes, hit.clone());
            let r = TapeReader::open(&bad[..]).unwrap();
            let what = format!("{:?}: sector {sector}", o.layout);
            let p = &r.pieces()[0];
            let listed = r.entries(0).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            let loss = r.index_loss(0).unwrap();
            let mut told: Vec<(u64, u64)> = p.gaps.clone();
            told.extend(loss.iter().flat_map(|l| l.gaps.iter().copied()));
            told.extend(p.cut.map(|c| (c, u64::MAX - c)));
            for (from, to, kind) in &all {
                let is_data = matches!(
                    kind,
                    BlockKind::Events | BlockKind::Series | BlockKind::Records
                );
                let lost = *from < hit.end && hit.start < *to;
                let named = told
                    .iter()
                    .any(|(at, n)| *at <= *from as u64 && *to as u64 <= at + n);
                let found = listed.iter().any(|e| e.offset == *from as u64);
                assert!(
                    !is_data || lost || named || found,
                    "{what}: {kind:?} at {from} not told of"
                );
            }
        }
    }
}

/// The index damaged with a block before it: the blocks past that one up to the index are not found, the reader names
/// them, and a lookup of a value that may lie there is not whole.
#[test]
fn what_the_scan_does_not_reach_is_named() {
    let o = options(Layout::UNALIGNED, false);
    let bytes = closed(&o, 1, 12);
    let (from, _) = finals(&bytes)[0];
    let all = blocks(&bytes);
    let hit = *all
        .iter()
        .rfind(|b| b.2 == BlockKind::Events && b.1 < from)
        .unwrap();
    let mut bad = bytes.clone();
    bad[from + 40] ^= 0x55;
    bad[hit.1 - 20] ^= 0x55;
    let r = TapeReader::open(&bad[..]).unwrap();
    let listed = r.entries(0).unwrap();
    assert!(
        listed
            .iter()
            .all(|e| e.offset < hit.0 as u64 || e.track_id == STATE_TRACK_ID)
    );
    let loss = r.index_loss(0).unwrap().unwrap();
    assert!(!loss.is_whole());
    assert_eq!(loss.gaps, [(hit.0 as u64, (from - hit.0) as u64)]);
    let got = r.state_at(0, Slot::Producer, u64::MAX).unwrap();
    assert!(!got.is_whole(), "{got:?}");
}

/// A source that counts the bytes read of it.
struct Counted<'a>(&'a [u8], std::cell::Cell<u64>);

impl ByteSource for Counted<'_> {
    type Error = ww_tape::reader::OutOfRange;
    fn size(&self) -> Result<u64, Self::Error> {
        self.0.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.1.set(self.1.get() + buf.len() as u64);
        self.0.read_at(offset, buf)
    }
}

/// The stretch without its index is scanned once, from the newest index block before it, however often it is asked.
#[test]
fn the_scan_is_short_and_runs_once() {
    let o = options(Layout::UNALIGNED, true);
    let bytes = closed(&o, 2, 200);
    let (from, _) = finals(&bytes)[1];
    let mut bad = bytes.clone();
    bad[from + 40] ^= 0x55;
    let src = Counted(&bad, std::cell::Cell::new(0));
    let r = TapeReader::open(&src).unwrap();
    r.entries(0).unwrap();
    let loss = r.index_loss(0).unwrap().unwrap().clone();
    assert!(
        loss.scanned > 0 && loss.scanned < bytes.len() as u64 / 4,
        "{loss:?}"
    );
    let before = src.1.get();
    r.entries(0).unwrap();
    r.definitions_at(0, 0).unwrap();
    assert_eq!(src.1.get(), before, "the entries are held");
}

/// A page listed before is read without its reader, its piece kept without entries: a damaged index costs it nothing, with
/// one scan for all the pages, also where the head of the index is lost and its pages come from what was found.
#[test]
fn a_page_reads_long_after_its_reader() {
    let bytes = closed(&options(Layout::UNALIGNED, true), 2, 200);
    let (from, to) = finals(&bytes)[1];
    for at in [from + 40, to - 200] {
        let mut bad = bytes.clone();
        bad[at] ^= 0x55;
        let (pages, piece) = {
            let r = TapeReader::open(&bad[..]).unwrap();
            let pages = r.piece_pages(0).unwrap();
            (pages, r.pieces()[0].without_entries())
        };
        let src = Counted(&bad, std::cell::Cell::new(0));
        let read = |p: &ww_tape::IndexPage| p.read_entries(&src, &piece).unwrap();
        let mut got: Vec<IndexEntry> = pages.iter().flat_map(read).collect();
        got.sort_by_key(|e| e.offset);
        let whole = TapeReader::open(&bytes[..]).unwrap().entries(0).unwrap();
        assert_eq!(unhashed(got), unhashed(whole), "a byte at {at}");
        assert!(piece.index_loss().unwrap().is_whole());
        let first = src.1.replace(0);
        for p in &pages {
            read(p);
        }
        // of a lost head they were found before the pages were given, else at the first page that doesn't read
        assert_eq!(first == 0, at == from + 40);
        assert!(src.1.get() <= first / 2, "found once: {first}");
    }
}

/// A closed piece with puts of `A`, then of `B`, to state track 5, whose final index and a block between the two puts
/// are damaged: the scan finds `A`, and not `B`.
fn value_in_the_lost_stretch() -> Vec<u8> {
    let mut w = begin_numbered(&rare_checkpoints(), Layout::UNALIGNED, &[state(5)]);
    define_all(&mut w, &[state(5)]);
    let tape = w.sink().tape();
    assert!(w.put(5, 0, b"A").unwrap());
    let between = tape.to_vec().unwrap().len();
    write(&mut w.w, 100..103);
    assert!(w.put(5, 10, b"B").unwrap());
    w.close_piece().unwrap();
    let mut bytes = tape.to_vec().unwrap();
    let index = finals(&bytes)[0].0;
    assert!(between + 40 < index);
    bytes[between + 36] ^= 0x55;
    bytes[index + 40] ^= 0x55;
    bytes
}

/// Writer options with no checkpoint in a small piece.
fn rare_checkpoints() -> WriterOptions {
    let mut o = crate::definitions::options(u64::MAX);
    o.index = ww_tape::index::IndexPolicy::default();
    o
}

/// The value of state track 5 a reader of `bytes` gives at the end of its last piece, when nothing newer can hide.
fn sure_value(bytes: &[u8]) -> Option<Vec<u8>> {
    let r = TapeReader::open(bytes).unwrap();
    let last = r.pieces().len() - 1;
    let track = TrackNum::new(5);
    let got = r.state_at(last, Slot::State { track }, u64::MAX).unwrap();
    got.is_whole().then(|| got.item.map(|s| s.item)).flatten()
}

/// A value whose newest record lies in a stretch no scan reached is never told as its older one: not by a reader, not
/// by a writer going on with the piece, which writes the older item again when it is put, and not by the piece that
/// writer's cut starts or a reader after it.
#[test]
fn a_value_in_the_lost_stretch_is_not_told_as_its_older_one() {
    let bytes = value_in_the_lost_stretch();
    assert_eq!(sure_value(&bytes), None);
    let again = || {
        let defined = [clock(crate::definitions::CLOCK), state(5)];
        let resumed = resume(&bytes, &rare_checkpoints());
        let mut w = Rig::with_numbers(resumed, numbers_of(&defined));
        define_all(&mut w, &defined);
        w
    };
    // put again at once, the older item is the newest from there on
    let mut w = again();
    let tape = w.sink().tape();
    assert!(
        w.put(5, 20, b"A").unwrap(),
        "the writer does not take it as in force"
    );
    w.close_piece().unwrap();
    assert_eq!(sure_value(&tape.to_vec().unwrap()), Some(b"A".to_vec()));
    // nothing put: neither the piece closed again nor the one a cut starts says a value
    let mut w = again();
    let tape = w.sink().tape();
    write(&mut w.w, 200..203);
    w.close_piece().unwrap();
    assert_eq!(sure_value(&tape.to_vec().unwrap()), None);
    let mut w = again();
    write(&mut w.w, 200..203);
    let Rig { w: done, defs } = w;
    let (_, next) = done.cut_on(&defs, MemSink::new()).unwrap();
    let tape = next.sink().tape();
    next.close().unwrap();
    let cut = tape.to_vec().unwrap();
    let r = TapeReader::open(&cut[..]).unwrap();
    let track = TrackNum::new(5);
    let got = r.state_at(0, Slot::State { track }, u64::MAX).unwrap();
    assert_eq!(
        got.item.map(|s| s.item),
        None,
        "the cut carries no older value"
    );
}
