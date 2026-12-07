//! A state track's puts in lists of their own ([TapeReader::state_pages]), apart from the definitions
//! ([TapeReader::definition_pages]): the definitions read no page of puts, and a lookup by tick
//! ([TapeReader::state_at_tick], [TapeReader::state_entries_in]) reads only the pages its ticks can be in.

use std::cell::RefCell;

use ww_tape::reader::{ByteSource, IndexPage};
use ww_tape::{Layout, MemSink, PutKey, Slot, TapeReader, TrackNum};

use crate::definitions::{Rig, begin_numbered, define_all, options, state, write_records};

const FIVE: TrackNum = TrackNum::new(5);
const SIX: TrackNum = TrackNum::new(6);
const PUTS: i64 = 40;

/// A byte source that keeps each read's offset and length.
struct Traced<'a> {
    bytes: &'a [u8],
    reads: RefCell<Vec<(u64, u64)>>,
}

impl ByteSource for Traced<'_> {
    type Error = ww_tape::reader::OutOfRange;

    fn size(&self) -> Result<u64, Self::Error> {
        self.bytes.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.reads
            .borrow_mut()
            .push((offset, u64::try_from(buf.len()).unwrap()));
        self.bytes.read_at(offset, buf)
    }
}

/// A closed piece of [PUTS] puts to state track 5 at ticks 0, 10, 20 and so on, and as many to track 6 five ticks
/// later, a final index of pages of 4 entries.
fn write() -> Vec<u8> {
    let states = [state(5), state(6)];
    let mut o = options(u64::MAX);
    o.index.page_entries = exact_units::Count::new(4);
    let mut w = begin_numbered(&o, Layout::UNALIGNED, &states);
    define_all(&mut w, &states);
    let tape = w.sink().tape();
    for k in 0..PUTS {
        assert!(w.put(5, k * 10, format!("five {k}").as_bytes()).unwrap());
        assert!(w.put(6, k * 10 + 5, format!("six {k}").as_bytes()).unwrap());
    }
    w.close_piece().unwrap();
    tape.to_vec().unwrap()
}

/// The pages among `pages` that a read of `reads` touches.
fn touched(start: u64, pages: &[IndexPage], reads: &[(u64, u64)]) -> Vec<IndexPage> {
    pages
        .iter()
        .filter(|p| {
            let (at, n) = p.span().expect("a page of a final index");
            let at = start + at;
            reads.iter().any(|&(o, l)| o < at + n && at < o + l)
        })
        .copied()
        .collect()
}

/// The definitions read no page of puts, at the open or after it; their own pages hold no put.
#[test]
fn the_definitions_read_no_page_of_puts() {
    let bytes = write();
    let r = TapeReader::open(Traced {
        bytes: &bytes,
        reads: RefCell::new(vec![]),
    })
    .unwrap();
    let start = r.pieces()[0].start;
    let puts: Vec<IndexPage> = [FIVE, SIX]
        .into_iter()
        .flat_map(|t| r.state_pages(0, t).unwrap())
        .collect();
    assert!(puts.len() >= 2 * 10, "{} pages of puts", puts.len());
    let defs = r.definition_pages(0).unwrap();
    assert_ne!(defs.len(), 0, "the definitions have pages");
    for page in &defs {
        let entries = r.page_entries(0, page).unwrap();
        assert!(
            entries
                .iter()
                .all(|e| e.state().unwrap().slot.is_definition())
        );
    }
    r.source().reads.borrow_mut().clear();
    let at = r.definitions_at(0, u64::MAX).unwrap();
    assert!(at.is_whole());
    let reads = r.source().reads.take();
    assert!(!reads.is_empty(), "the definitions are read");
    assert_eq!(touched(start, &puts, &reads), vec![]);
}

/// A lookup by tick reads only the page whose puts' ticks hold it, of its own track: the put in force at tick 175
/// of track 5 is the one at 170, and of track 6 the one at 175.
#[test]
fn a_lookup_by_tick_reads_only_its_pages() {
    let bytes = write();
    let r = TapeReader::open(Traced {
        bytes: &bytes,
        reads: RefCell::new(vec![]),
    })
    .unwrap();
    let start = r.pieces()[0].start;
    for (track, other, at, want) in [(FIVE, SIX, 170, "five 17"), (SIX, FIVE, 175, "six 17")] {
        let pages = r.state_pages(0, track).unwrap();
        let others = r.state_pages(0, other).unwrap();
        let holding: Vec<IndexPage> = pages
            .iter()
            .filter(|p| p.row.first_tick <= 175 && at <= p.row.last_tick)
            .copied()
            .collect();
        r.source().reads.borrow_mut().clear();
        let found = r.state_at_tick(0, Slot::State { track }, 175).unwrap();
        let reads = r.source().reads.take();
        assert_eq!(holding.len(), 1);
        let item = found.item.unwrap();
        assert_eq!(item.item, want.as_bytes());
        assert_eq!(found.lost, vec![]);
        assert_eq!(touched(start, &pages, &reads), holding);
        assert_eq!(touched(start, &others, &reads), vec![]);
    }
    // before every put: nothing, and only the index's rows read, no page
    let pages = r.state_pages(0, FIVE).unwrap();
    r.source().reads.borrow_mut().clear();
    let found = r.state_at_tick(0, Slot::State { track: FIVE }, -1).unwrap();
    assert!(found.item.is_none());
    assert_eq!(touched(start, &pages, &r.source().reads.take()), vec![]);
}

/// The puts of a track within a tick range are those its pages reaching the range hold, in file order.
#[test]
fn the_puts_in_a_tick_range_read_only_their_pages() {
    let bytes = write();
    let r = TapeReader::open(Traced {
        bytes: &bytes,
        reads: RefCell::new(vec![]),
    })
    .unwrap();
    let start = r.pieces()[0].start;
    let pages = r.state_pages(0, FIVE).unwrap();
    let all: Vec<_> = r
        .state_entries(0)
        .unwrap()
        .into_iter()
        .filter(|(_, s)| s.slot == Slot::State { track: FIVE })
        .collect();
    assert_eq!(all.len(), usize::try_from(PUTS).unwrap());
    r.source().reads.borrow_mut().clear();
    let got = r.state_entries_in(0, FIVE, 95..=215).unwrap();
    let reads = r.source().reads.take();
    let ticks: Vec<i64> = got.iter().map(|(_, s)| s.ticks).collect();
    assert_eq!(ticks, (10..=21).map(|k| k * 10).collect::<Vec<_>>());
    let want: Vec<_> = all
        .iter()
        .filter(|(_, s)| (95..=215).contains(&s.ticks))
        .copied()
        .collect();
    assert_eq!(got, want);
    let reaching: Vec<IndexPage> = pages
        .iter()
        .filter(|p| p.row.reaches_ticks(95, 215))
        .copied()
        .collect();
    assert!(reaching.len() < pages.len() / 2);
    assert_eq!(touched(start, &pages, &reads), reaching);
}

/// The puts of track `track` piece `i` holds and a reader keeps: in file order, each whose tick and item hash differ
/// from the last kept of the track, `last` going on from the pieces before.
fn kept_puts(r: &TapeReader<&[u8]>, i: usize, track: TrackNum, last: &mut Option<PutKey>) -> u64 {
    let mut puts: Vec<_> = r
        .state_entries(i)
        .unwrap()
        .into_iter()
        .filter(|(_, s)| s.slot == Slot::State { track })
        .collect();
    puts.sort_by_key(|(e, _)| e.offset);
    let mut kept = 0;
    for (_, s) in puts {
        let put = Some(PutKey {
            ticks: s.ticks,
            hash: s.hash,
        });
        if put != *last {
            kept += 1;
            *last = put;
        }
    }
    kept
}

/// The rows of each state track's pages count the puts a reader keeps: a chain of three pieces whose puts are
/// copied at uses, by the first copies and by the carry at each cut sums the rows' counts of each piece to the puts
/// kept, and each later piece's first page takes its first put, the carried one, as a copy.
#[test]
fn page_rows_count_the_puts_a_reader_keeps() {
    let states = [state(5), state(6)];
    let mut o = options(512);
    o.index.page_entries = exact_units::Count::new(2);
    let mut w = begin_numbered(&o, Layout::UNALIGNED, &states);
    define_all(&mut w, &states);
    let mut tapes = vec![w.sink().tape()];
    let pieces: [&[(i64, &str)]; 3] = [
        &[
            (0, "A"),
            (0, "A"),
            (10, "B"),
            (10, "B"),
            (20, "B"),
            (30, "A"),
        ],
        &[(30, "A"), (40, "C"), (40, "C"), (50, "D")],
        &[(60, "D"), (70, "E")],
    ];
    for (k, puts) in pieces.iter().enumerate() {
        if k > 0 {
            let Rig { w: done, defs } = w;
            let (_, next) = done.cut_on(&defs, MemSink::new()).unwrap();
            w = Rig { w: next, defs };
            tapes.push(w.sink().tape());
        }
        for &(t, item) in *puts {
            w.put(5, t, item.as_bytes()).unwrap();
            w.put(6, t + 1, format!("six {}", t / 20).as_bytes())
                .unwrap();
            write_records(&mut w, t, 30);
        }
    }
    w.close_piece().unwrap();
    for track in [FIVE, SIX] {
        let (mut last, mut entries, mut kept, mut counted) = (None, 0, 0, 0);
        for (k, tape) in tapes.iter().enumerate() {
            let bytes = tape.to_vec().unwrap();
            let r = TapeReader::open(&bytes[..]).unwrap();
            let pages = r.state_pages(0, track).unwrap();
            assert!(pages.len() >= 2, "piece {k}: {} pages", pages.len());
            let rows: Vec<_> = pages.iter().map(|p| p.row.puts.unwrap()).collect();
            // the carry at the cut is the first put of each later piece, a copy of the last of the piece before
            assert_eq!(rows[0].first_copy, k > 0, "piece {k}");
            if k == 0 {
                // a page that starts with a copy of the last put of the page before
                assert!(rows[1..].iter().any(|p| p.first_copy), "{rows:?}");
            }
            for page in &pages {
                assert_eq!(r.page_entries(0, page).unwrap().len(), page.count);
                entries += page.count;
            }
            let piece_kept = kept_puts(&r, 0, track, &mut last);
            let piece_counted: u64 = rows.iter().map(|p| u64::from(p.fresh)).sum();
            assert_eq!(piece_counted, piece_kept, "track {track:?} piece {k}");
            assert!(r.verify(0).unwrap().holds, "piece {k} verifies");
            kept += piece_kept;
            counted += piece_counted;
        }
        assert_eq!(counted, kept, "track {track:?}");
        assert!(entries as u64 > kept + 3, "{entries} entries, {kept} kept");
    }
}

/// A state track the cut's definitions leave out isn't carried, but the next piece's head still names it, so its
/// newest put comes before the next piece's: a put there of the same item at the same tick is a copy.
#[test]
fn a_put_of_a_track_not_carried_repeating_the_last_is_a_copy() {
    let states = [state(5), state(6)];
    let mut w = begin_numbered(&options(u64::MAX), Layout::UNALIGNED, &states);
    define_all(&mut w, &states);
    w.put(5, 0, b"A").unwrap();
    w.put(6, 1, b"x").unwrap();
    let five_only = crate::definitions::held(&[
        crate::definitions::clock(crate::definitions::CLOCK),
        state(5),
    ]);
    let Rig { w: done, defs } = w;
    let (_, next) = done.cut_on(&five_only, MemSink::new()).unwrap();
    let mut w = Rig { w: next, defs };
    let tape = w.sink().tape();
    w.put(6, 1, b"x").unwrap();
    w.put(6, 2, b"y").unwrap();
    w.close_piece().unwrap();
    let bytes = tape.to_vec().unwrap();
    let r = TapeReader::open(&bytes[..]).unwrap();
    let of = |track| {
        r.state_entries(0)
            .unwrap()
            .into_iter()
            .filter(|(_, s)| s.slot == Slot::State { track })
            .count()
    };
    assert_eq!(of(FIVE), 1, "track 5 carried");
    assert_eq!(of(SIX), 2, "track 6 not carried: only its two puts");
    let head = &r.head(0).unwrap().head.as_ref().unwrap().1;
    assert!(
        head.iter().any(|t| t.track_number == SIX),
        "the head names track 6"
    );
    let rows: Vec<_> = r
        .state_pages(0, SIX)
        .unwrap()
        .iter()
        .map(|p| p.row.puts.unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].first_copy,
        "x at tick 1 repeats the last put before the cut"
    );
    assert_eq!(rows[0].fresh, 1, "y");
    assert!(r.verify(0).unwrap().holds, "the piece verifies");
}
