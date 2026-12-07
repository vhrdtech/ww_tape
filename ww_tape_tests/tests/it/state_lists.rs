//! A state track's puts in lists of their own ([TapeReader::state_pages]), apart from the definitions
//! ([TapeReader::definition_pages]): the definitions read no page of puts, and a lookup by tick
//! ([TapeReader::state_at_tick], [TapeReader::state_entries_in]) reads only the pages its ticks can be in.

use std::cell::RefCell;

use ww_tape::reader::{ByteSource, IndexPage};
use ww_tape::{Layout, Slot, TapeReader, TrackNum};

use crate::definitions::{begin_numbered, define_all, options, state};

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
