//! A track's index entries a page at a time ([TapeReader::track_pages], [TapeReader::page_entries]): a closed piece
//! reads the page rows of its final index alone and one page's entries, checked by its row; a scanned piece pages the
//! entries it holds.

use ww_tape::index::{IndexPolicy, KeptFacts, ListKey};
use ww_tape::{ItemNum, MemSink, SyncPolicy, TapeReader, TapeWriter, TrackId};

use crate::definitions::base_defs;
use crate::pieces::{chunk, chunk_id, column};

/// Chunks 0 to 9 of track 1 and 0 to 3 of track 0, a final index of pages of 3 entries; the bytes, closed or not.
fn write(close: bool) -> Vec<u8> {
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let tape = w.sink().tape();
    w.set_index_policy(IndexPolicy {
        page_entries: exact_units::Count::new(3),
        ..IndexPolicy::default()
    })
    .unwrap();
    for k in 0..10 {
        let (h, c) = chunk(1, k);
        w.write_chunk(base_defs(), &h, &column(&c)).unwrap();
        if k < 4 {
            let (h, c) = chunk(0, k);
            w.write_chunk(base_defs(), &h, &column(&c)).unwrap();
        }
    }
    if close {
        w.close().unwrap();
    } else {
        drop(w);
    }
    tape.to_vec().unwrap()
}

/// The pages of a closed piece hold the track's entries, 3 a page, each row their bounds; a lookup by items reads only
/// the page that holds them.
#[test]
fn a_closed_piece_reads_a_track_a_page_at_a_time() {
    let bytes = write(true);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let track = chunk_id(1);
    let pages = r.track_pages(0, track).unwrap();
    assert_eq!(
        pages.iter().map(|p| p.count).collect::<Vec<_>>(),
        [3, 3, 3, 1]
    );
    let entries = r.track_entries(0, track).unwrap();
    let mut all = vec![];
    for (k, page) in pages.iter().enumerate() {
        let got = r.page_entries(0, page).unwrap();
        assert_eq!(got, entries[k * 3..k * 3 + page.count]);
        assert_eq!(page.row.first_item, got[0].first_item);
        assert_eq!(page.row.end_item, got.last().unwrap().end_item());
        assert_eq!(page.row.first_tick, got[0].first_tick);
        assert_eq!(page.row.last_tick, got.last().unwrap().last_tick);
        all.extend(got);
    }
    assert_eq!(all, entries);
    // item 375 is in chunk 7, items 350..400
    let (from, to) = (ItemNum::new(375), ItemNum::new(376));
    let holding: Vec<_> = pages
        .iter()
        .filter(|p| p.row.holds_items(from, to))
        .collect();
    assert_eq!(holding.len(), 1);
    let got = r.page_entries(0, holding[0]).unwrap();
    assert!(
        got.iter()
            .any(|e| e.first_item <= from && to <= e.end_item())
    );
    assert_eq!(r.track_pages(0, TrackId::new(999)).unwrap(), vec![]);
    assert_eq!(r.track_pages(0, chunk_id(0)).unwrap().len(), 2);
}

/// `bytes` with a block damaged that its index lists and no checkpoint does, so a scan ends there.
fn end_the_scan(bytes: &mut [u8]) {
    let r = TapeReader::open(&bytes[..]).unwrap();
    let start = r.pieces()[0].start;
    let entries = r.entries(0).unwrap();
    let hit = entries
        .iter()
        .rfind(|e| e.kind == ww_tape::BlockKind::Events)
        .unwrap();
    let at = start + hit.offset + 33;
    drop(r);
    bytes[at as usize] ^= 1;
}

/// A flipped bit in one page's entries costs that page alone: the other pages read, and so do the rows. Its entries are
/// found by a scan, and where that doesn't reach every block the page is refused.
#[test]
fn a_damaged_page_is_found_again_or_refused_alone() {
    let good = write(true);
    let r = TapeReader::open(&good[..]).unwrap();
    let track = chunk_id(1);
    let entries = r.track_entries(0, track).unwrap();
    let start = r.pieces()[0].start;
    let ix = r.pieces()[0].close.as_ref().unwrap().0.final_index.unwrap();
    // the second page's first entry's offset field, found by its value in the index block
    let needle = entries[3].offset.to_le_bytes();
    let at = (start + ix) as usize;
    let hit = at + good[at..].windows(8).position(|w| w == needle).unwrap();
    let offsets = |e: &[ww_tape::index::IndexEntry]| e.iter().map(|e| e.offset).collect::<Vec<_>>();
    let mut bytes = good.clone();
    for scanned in [false, true] {
        bytes.copy_from_slice(&good);
        if !scanned {
            end_the_scan(&mut bytes);
        }
        bytes[hit] ^= 1;
        let r = TapeReader::open(&bytes[..]).unwrap();
        let pages = r.track_pages(0, track).unwrap();
        assert_eq!(pages.len(), 4, "the rows read without the entries");
        for (k, page) in pages.iter().enumerate() {
            let got = page.read_entries(r.source(), &r.pieces()[0]);
            match (k, scanned) {
                (1, false) => assert!(got.is_err(), "the damaged page"),
                (1, true) => assert_eq!(offsets(&got.unwrap()), offsets(&entries[3..6])),
                _ => assert_eq!(got.unwrap(), entries[k * 3..k * 3 + page.count]),
            }
        }
    }
    let r = TapeReader::open(&bytes[..]).unwrap();
    let whole = r.track_entries(0, track).unwrap();
    assert_eq!(offsets(&whole), offsets(&entries), "the whole list");
}

/// A piece without a close pages the entries its scan holds, as many a page as a final index of the default policy.
#[test]
fn a_scanned_piece_pages_its_entries() {
    let bytes = write(false);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert!(r.pieces()[0].close.is_none());
    let track = chunk_id(1);
    let pages = r.track_pages(0, track).unwrap();
    let per = ww_tape::index::DEFAULT_PAGE_ENTRIES.get() as usize;
    assert_eq!(pages.len(), 10usize.div_ceil(per));
    let mut all = vec![];
    for page in &pages {
        all.extend(r.page_entries(0, page).unwrap());
    }
    assert_eq!(all, r.track_entries(0, track).unwrap());
    // a page of another piece's place or track doesn't read
    let closed = write(true);
    let c = TapeReader::open(&closed[..]).unwrap();
    let other = c.track_pages(0, track).unwrap();
    assert!(r.page_entries(0, &other[0]).is_err());
    assert!(c.page_entries(0, &pages[0]).is_err());
}

/// A closed piece whose final index is of a kind this build doesn't read: its tracks are paged from a scan, the same
/// as a raw scan's; a scan pages each track's list as a scanned piece's, each page read again alone and checked by its
/// row.
#[test]
fn an_index_of_an_unknown_kind_is_skipped_and_a_scan_pages_its_lists() {
    let bytes = crate::reserved::with_final_index_of_kind(&write(true), 4);
    let by_tail = TapeReader::open(&bytes[..]).unwrap();
    assert!(by_tail.pieces()[0].close.is_some());
    assert_eq!(by_tail.pieces()[0].unknown_index, Some(4));
    let scan = ww_tape::OpenOptions {
        medium: ww_tape::Medium::Raw,
        ..ww_tape::OpenOptions::default()
    };
    let r = TapeReader::open_with(&bytes[..], scan).unwrap();
    let mut ids: Vec<_> = r.entries(0).unwrap().iter().map(|e| e.track_id).collect();
    ids.sort();
    ids.dedup();
    assert_ne!(ids, vec![]);
    let per = ww_tape::index::DEFAULT_PAGE_ENTRIES.get() as usize;
    for id in ids {
        let pages = r.track_pages(0, id).unwrap();
        let want = r.track_entries(0, id).unwrap();
        assert_eq!(pages.len(), want.len().div_ceil(per), "{id:?}");
        let mut all = vec![];
        for page in &pages {
            all.extend(r.page_entries(0, page).unwrap());
        }
        assert_eq!(all, want, "{id:?}");
        assert_eq!(by_tail.track_pages(0, id).unwrap(), pages, "{id:?}");
    }
}

/// A page read from the bytes alone ([IndexPage::read_entries]), long after the reader that listed it is gone, holds
/// what the reader reads, closed or scanned.
#[test]
fn a_page_reads_without_its_reader() {
    for close in [true, false] {
        let bytes = write(close);
        let (piece, pages, want) = {
            let r = TapeReader::open(&bytes[..]).unwrap();
            let pages = r.piece_pages(0).unwrap();
            let want: Vec<_> = pages
                .iter()
                .map(|p| r.page_entries(0, p).unwrap())
                .collect();
            (r.pieces()[0].clone(), pages, want)
        };
        // a source behind a trait object reads as well
        let slice: &[u8] = &bytes;
        let dyn_src: &dyn ww_tape::ByteSource<Error = ww_tape::reader::OutOfRange> = &slice;
        for (page, want) in pages.iter().zip(&want) {
            assert_eq!(&page.read_entries(&bytes[..], &piece).unwrap(), want);
            assert_eq!(&page.read_entries(dyn_src, &piece).unwrap(), want);
        }
        // the piece of another tape refuses it
        let other = TapeReader::open(&write(!close)[..]).unwrap().pieces()[0].clone();
        assert!(pages[0].read_entries(&bytes[..], &other).is_err());
    }
}

/// A page whose row or count a caller changed reads no entry: the row's CRC and bounds are those of the bytes.
#[test]
fn a_hostile_row_is_refused() {
    let bytes = write(true);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let piece = &r.pieces()[0];
    let page = r.track_pages(0, chunk_id(1)).unwrap()[1];
    assert!(page.read_entries(&bytes[..], piece).is_ok());
    let mut hostile = vec![];
    let mut p = page;
    p.row.first_item = ItemNum::new(p.row.first_item.get() + 1);
    hostile.push(p);
    let mut p = page;
    p.row.crc ^= 1;
    hostile.push(p);
    let mut p = page;
    p.count += 1;
    hostile.push(p);
    let mut p = page;
    p.count = usize::MAX;
    hostile.push(p);
    let mut p = page;
    p.track_id = chunk_id(0);
    hostile.push(p);
    for p in hostile {
        assert!(p.read_entries(&bytes[..], piece).is_err(), "{p:?}");
        assert!(r.page_entries(0, &p).is_err(), "{p:?}");
    }
    // bytes cut short of the page
    let (at, n) = page.span().unwrap();
    let short = &bytes[..(piece.start + at + n - 1) as usize];
    assert!(page.read_entries(short, piece).is_err());
}

/// A final page's span is where its entries are: the pages of a list abut, and a flipped bit inside one span fails
/// that page alone. A page the piece holds has none.
#[test]
fn a_span_names_a_damaged_page() {
    let good = write(true);
    let r = TapeReader::open(&good[..]).unwrap();
    let start = r.pieces()[0].start;
    let pages = r.track_pages(0, chunk_id(1)).unwrap();
    let spans: Vec<_> = pages.iter().map(|p| p.span().unwrap()).collect();
    for w in spans.windows(2) {
        assert_eq!(w[0].0 + w[0].1, w[1].0, "a list's pages abut");
    }
    for (page, (_, n)) in pages.iter().zip(&spans) {
        assert_eq!(*n % page.count as u64, 0);
    }
    let (at, n) = spans[2];
    let mut bytes = good.clone();
    end_the_scan(&mut bytes);
    bytes[(start + at + n / 2) as usize] ^= 1;
    let r = TapeReader::open(&bytes[..]).unwrap();
    let pages = r.track_pages(0, chunk_id(1)).unwrap();
    let damaged: Vec<_> = pages
        .iter()
        .filter(|p| r.page_entries(0, p).is_err())
        .map(|p| p.span().unwrap())
        .collect();
    assert_eq!(damaged, [(at, n)]);
    let scanned = write(false);
    let s = TapeReader::open(&scanned[..]).unwrap();
    assert!(s.piece_pages(0).unwrap().iter().all(|p| p.span().is_none()));
}

/// A piece's pages are every track's, each track's as [TapeReader::track_pages] gives them, by ascending track id;
/// their entries merged in file order are the piece's.
#[test]
fn a_piece_pages_every_track() {
    for close in [true, false] {
        let bytes = write(close);
        let r = TapeReader::open(&bytes[..]).unwrap();
        let pages = r.piece_pages(0).unwrap();
        let mut ids: Vec<_> = r.entries(0).unwrap().iter().map(|e| e.track_id).collect();
        ids.sort();
        ids.dedup();
        let per_track: Vec<_> = ids
            .iter()
            .flat_map(|id| r.track_pages(0, *id).unwrap())
            .collect();
        assert_eq!(pages, per_track, "closed {close}");
        let mut merged: Vec<_> = pages
            .iter()
            .flat_map(|p| p.read_entries(&bytes[..], &r.pieces()[0]).unwrap())
            .collect();
        merged.sort_by_key(|e| e.offset);
        assert!(ww_tape::index::in_file_order(&merged));
        assert_eq!(merged, r.entries(0).unwrap(), "closed {close}");
        // a chunk's entry merged twice overlaps itself
        let chunk = *merged.iter().find(|e| e.track_id == chunk_id(1)).unwrap();
        merged.push(chunk);
        merged.sort_by_key(|e| e.offset);
        assert!(!ww_tape::index::in_file_order(&merged));
    }
}

/// Pieces of `firsts` chunks of track 1 each, written one after the other, a final index of pages of 3 entries: the
/// bytes of the chain.
fn chain(pieces: &[&[u64]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for firsts in pieces {
        let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        w.set_index_policy(IndexPolicy {
            page_entries: exact_units::Count::new(3),
            ..IndexPolicy::default()
        })
        .unwrap();
        for k in *firsts {
            let (h, c) = chunk(1, *k);
            w.write_chunk(base_defs(), &h, &column(&c)).unwrap();
        }
        w.close().unwrap();
        bytes.extend(tape.to_vec().unwrap());
    }
    bytes
}

/// A list's group facts built from the page rows of a chain's closed pieces alone are those of its entries: chunks
/// kept, items, bytes, the largest block, gaps and the step. No entry is read for them.
#[test]
fn a_lists_group_facts_read_from_its_rows_alone() {
    let first: Vec<u64> = (0..10).collect();
    let second: Vec<u64> = (10..17).chain(20..24).collect();
    let bytes = chain(&[&first, &second]);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(r.pieces().len(), 2);
    let track = chunk_id(1);
    let (mut rows, mut entries) = (vec![], vec![]);
    for i in 0..2 {
        let pages = r.track_pages(i, track).unwrap();
        assert!(
            pages
                .iter()
                .all(|p| p.key == ListKey::of(&r.track_entries(i, track).unwrap()[0]))
        );
        rows.extend(pages.iter().map(|p| p.row));
        entries.extend(r.track_entries(i, track).unwrap());
    }
    let from_rows = KeptFacts::of_rows(&rows).expect("every page kept all its entries, apart");
    assert_eq!(from_rows, KeptFacts::of_entries(&entries));
    assert_eq!((from_rows.kept, from_rows.copies), (21, 0));
    assert_eq!(
        (from_rows.items.get(), from_rows.gaps, from_rows.step),
        (21 * 50, 1, None)
    );
    assert_eq!(
        from_rows.bytes.get(),
        entries.iter().map(|e| u64::from(e.len)).sum::<u64>()
    );
    assert_eq!(
        from_rows.largest.get(),
        entries.iter().map(|e| e.len).max().unwrap()
    );
    assert!(rows.iter().all(|r| r.number == Some(2)));
    // the first piece alone abuts: a step of 50
    let first_rows = &rows[..r.track_pages(0, track).unwrap().len()];
    assert_eq!(KeptFacts::of_rows(first_rows).unwrap().step, Some(50));
}

/// A chain holding a piece's chunks twice: the rows of the copy start inside the items kept, so they don't say the
/// list's facts, and its entries are passed over as copies.
#[test]
fn a_copied_piece_is_read_by_its_entries() {
    let first: Vec<u64> = (0..10).collect();
    let bytes = chain(&[&first, &first[4..]]);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let track = chunk_id(1);
    let (mut rows, mut entries) = (vec![], vec![]);
    for i in 0..r.pieces().len() {
        rows.extend(r.track_pages(i, track).unwrap().iter().map(|p| p.row));
        entries.extend(r.track_entries(i, track).unwrap());
    }
    assert_eq!(KeptFacts::of_rows(&rows), None);
    let k = KeptFacts::of_entries(&entries);
    assert_eq!(
        (k.kept, k.copies, k.items.get(), k.step),
        (10, 6, 500, Some(50))
    );
}
