//! Group facts of a list's pages ([KeptFacts]): taken from entries by first item, stated per page row, and added up
//! from the rows alone where they say them.

use super::*;
use crate::tests::id;

/// A series chunk of track 7 at `offset`, holding items `first..first + count`, ticks `first..first + count`.
fn chunk(offset: u64, first: u64, count: u64) -> IndexEntry {
    IndexEntry {
        offset,
        len: 64 + (first % 7) as u32,
        kind: BlockKind::Series,
        level: 0,
        tree: 0,
        track_id: TrackId::new(7),
        number: 3,
        second: 0,
        first_item: ItemNum::new(first),
        count,
        first_tick: first as i64,
        last_tick: (first + count.max(1) - 1) as i64,
        latest_end: (first + count.max(1) - 1) as i64,
        repeat: false,
        relation_break: false,
        grid_start: false,
        unit: crate::piece::UnitHash::NONE,
        unhashed: true,
        range: None,
        tile: None,
        key: None,
        deleted: false,
    }
}

/// Chunks at items `firsts`, `count` each, in file order 100 bytes apart.
fn chunks(firsts: &[u64], count: u64) -> Vec<IndexEntry> {
    let at = (0u64..).map(|k| 100 * k);
    firsts
        .iter()
        .zip(at)
        .map(|(f, o)| chunk(o, *f, count))
        .collect()
}

/// The rows of `entries` in a final index of pages of `p`, read back.
fn rows_of(entries: &[IndexEntry], p: u32) -> Vec<PageRow> {
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 1 << 20,
        prev: None,
        page_entries: p,
    };
    let mut buf = vec![0u8; index_len(&head, entries, &[])];
    write_index(&mut buf, id(5), &head, entries, &[], &[]).unwrap();
    let block = Block::read(&buf).unwrap();
    let ix = IndexBlock::read(&block).unwrap();
    let list = ix.lists().next().unwrap();
    ix.pages(&list).collect()
}

#[test]
fn abutting_chunks_of_one_size_have_a_step() {
    let e = chunks(&[0, 10, 20, 30, 40], 10);
    let k = KeptFacts::of_entries(&e);
    assert_eq!((k.kept, k.copies, k.items.get(), k.gaps), (5, 0, 50, 0));
    assert_eq!(k.step, Some(10));
    assert_eq!(
        k.bytes.get(),
        e.iter().map(|e| u64::from(e.len)).sum::<u64>()
    );
    assert_eq!(k.largest.get(), e.iter().map(|e| e.len).max().unwrap());
    assert_eq!(
        (k.end_item, k.last_tick, k.sane),
        (ItemNum::new(50), 49, true)
    );
}

#[test]
fn a_gap_counts_and_ends_the_step() {
    // past 0 at the start: a gap that keeps the step
    let k = KeptFacts::of_entries(&chunks(&[20, 30, 40], 10));
    assert_eq!((k.gaps, k.step), (1, Some(10)));
    let k = KeptFacts::of_entries(&chunks(&[0, 10, 30, 40], 10));
    assert_eq!((k.gaps, k.step, k.items.get()), (1, None, 40));
    let mut e = chunks(&[0, 10, 20], 10);
    e[2].count = 5;
    assert_eq!(KeptFacts::of_entries(&e).step, None);
}

#[test]
fn copies_are_passed_over() {
    // a second chunk at 10, one starting inside the chunk at 10 and one of no items: copies
    let mut e = chunks(&[0, 10, 10, 15, 20], 10);
    e.push(chunk(600, 30, 0));
    let k = KeptFacts::of_entries(&e);
    assert_eq!((k.kept, k.copies, k.items.get(), k.gaps), (3, 3, 30, 0));
    // of one first item, the first in chain order is kept
    let mut e = chunks(&[0, 0], 10);
    e[1].count = 20;
    assert_eq!(KeptFacts::of_entries(&e).items.get(), 10);
    // out of file order, taken by first item
    let k = KeptFacts::of_entries(&chunks(&[20, 0, 10], 10));
    assert_eq!((k.kept, k.copies, k.step), (3, 0, Some(10)));
}

#[test]
fn an_entry_that_cant_be_ends_what_is_kept() {
    let mut e = chunks(&[0, 10, 20, 30], 10);
    e[2].last_tick = e[2].first_tick - 1;
    let k = KeptFacts::of_entries(&e);
    assert_eq!((k.kept, k.sane), (2, false));
    let mut e = chunks(&[0, 10], 10);
    e[1].first_item = ItemNum::MAX;
    assert!(!KeptFacts::of_entries(&e).sane);
    // a kept chunk starting before the last tick of the one before
    let mut e = chunks(&[0, 10, 20], 10);
    e[2].first_tick = 15;
    let k = KeptFacts::of_entries(&e);
    assert_eq!((k.kept, k.sane), (2, false));
    // a copy going back in time is passed over, not an end
    let mut e = chunks(&[0, 10, 5], 10);
    e[2].first_tick = -100;
    assert!(KeptFacts::of_entries(&e).sane);
}

/// Each row states the facts of its page taken alone; the rows of a list say the list's facts where each page kept
/// every entry and the pages are apart, in any order of pages.
#[test]
fn a_lists_facts_from_its_rows_are_its_entries() {
    let firsts: Vec<u64> = (0..40).map(|k| k * 10).collect();
    for p in [1, 3, 8, 64] {
        for (case, e) in [
            ("abutting", chunks(&firsts, 10)),
            (
                "from 100",
                chunks(&firsts.iter().map(|f| f + 100).collect::<Vec<_>>(), 10),
            ),
            (
                "gaps",
                chunks(&firsts.iter().map(|f| f * 2).collect::<Vec<_>>(), 10),
            ),
            // pages in sample order each, the pages backwards in the file
            ("pages backwards", {
                let pages: Vec<&[u64]> = firsts.rchunks(p as usize).collect();
                chunks(&pages.concat(), 10)
            }),
        ] {
            let rows = rows_of(&e, p);
            let from_rows = KeptFacts::of_rows(&rows);
            assert_eq!(
                from_rows,
                Some(KeptFacts::of_entries(&e)),
                "{case}, pages of {p}"
            );
        }
    }
}

#[test]
fn rows_that_dont_say_the_facts_say_none() {
    let firsts: Vec<u64> = (0..12).map(|k| k * 10).collect();
    // a copy in page 2: two chunks at 40
    let mut e = chunks(&firsts, 10);
    e[5].first_item = ItemNum::new(40);
    let rows = rows_of(&e, 4);
    assert_eq!(rows[1].kept.unwrap().copies, 1);
    assert_eq!(KeptFacts::of_rows(&rows), None);
    // a copy across pages: page 2 starts inside page 1
    let mut e = chunks(&firsts, 10);
    e[4].first_item = ItemNum::new(35);
    e[4].first_tick = 35;
    let rows = rows_of(&e, 4);
    assert!(rows.iter().all(|r| r.kept.unwrap().copies == 0));
    assert_eq!(KeptFacts::of_rows(&rows), None);
    // a page out of order of first item states no facts
    let mut e = chunks(&firsts, 10);
    e.swap(1, 2);
    (e[1].offset, e[2].offset) = (e[2].offset, e[1].offset);
    let rows = rows_of(&e, 4);
    assert_eq!(rows[0].kept, None);
    assert!(rows[1].kept.is_some());
    assert_eq!(KeptFacts::of_rows(&rows), None);
    // an end in page 2: the rows after it add nothing, the end is read from the page
    let mut e = chunks(&firsts, 10);
    e[6].last_tick = -5;
    let rows = rows_of(&e, 4);
    assert!(!rows[1].kept.unwrap().sane);
    assert_eq!(KeptFacts::of_rows(&rows), None);
    let mut k = KeptFacts::NONE;
    assert!(k.push_row(&rows[0]));
    assert!(!k.push_row(&rows[1]));
    for e in &e[4..8] {
        k.push(e);
    }
    assert!(k.push_row(&rows[2]));
    assert_eq!(k, KeptFacts::of_entries(&e));
}

#[test]
fn a_row_states_its_number_when_one() {
    let mut e = chunks(&[0, 10, 20, 30], 10);
    assert!(rows_of(&e, 4).iter().all(|r| r.number == Some(3)));
    e[3].number = 4;
    let rows = rows_of(&e, 2);
    assert_eq!((rows[0].number, rows[1].number), (Some(3), None));
}

#[test]
fn a_row_reads_back_as_written() {
    let mut e = chunks(&[0, 10, 10, 30, 40, 50], 10);
    e[5].last_tick = 0;
    for p in [1, 2, 4, 6] {
        let entries: Vec<u8> = e.iter().flat_map(IndexEntry::encode).collect();
        let page_len = p * ENTRY_LEN;
        for (page, row) in entries.chunks(page_len).zip(rows_of(&e, p as u32)) {
            let of = PageRow::of_entries(page, ENTRY_LEN);
            assert_eq!(of, row);
            let bytes = of.encode();
            assert_eq!(PageRow::of_layout(zerocopy::transmute_ref!(&bytes)), of);
        }
    }
}

/// A row whose group facts or track number say other than its entries, under a good rows CRC, is refused by a whole
/// read and by its page's read alike.
#[test]
fn a_forged_group_fact_is_refused() {
    let e = chunks(&[0, 10, 20, 30], 10);
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 1 << 20,
        prev: None,
        page_entries: 4,
    };
    let mut good = vec![0u8; index_len(&head, &e, &[])];
    write_index(&mut good, id(5), &head, &e, &[], &[]).unwrap();
    let ix = IndexBlock::read_head(&good).unwrap();
    let list = ix.lists().next().unwrap();
    let (row_at, rows_len) = ix.rows_range(&list);
    let rows_crc_at = DIR_AT + 32;
    // flags bits 1 to 3, then each group fact and the number
    let hits = [(4, 2), (4, 4), (4, 8)]
        .into_iter()
        .chain([64, 68, 72, 76, 80, 88, 96, 104].map(|at| (at, 1)));
    for (at, bit) in hits {
        let mut bytes = good.clone();
        bytes[row_at + at] ^= bit;
        let rows_crc = crate::CRC.checksum(&bytes[row_at..row_at + rows_len]);
        bytes[rows_crc_at..rows_crc_at + 4].copy_from_slice(&rows_crc.to_le_bytes());
        restamp_head(&mut bytes);
        seal(&mut bytes);
        let block = Block::read(&bytes).expect("a good block");
        assert_eq!(
            IndexBlock::read(&block).err(),
            Some(IndexError::BadEntries),
            "byte {at}, bit {bit}"
        );
        let ix = IndexBlock::read_head(&bytes).unwrap();
        let (from, n, _) = ix.page_range(&list, 0).unwrap();
        assert!(
            ix.page_entries(&list, 0, &bytes[from..from + n]).is_err(),
            "byte {at}, bit {bit}"
        );
    }
}
