//! ww_tape index, close, tail and piece head blocks and the positional reader on any bytes: decoding never panics,
//! a reader opens any bytes and every entry it gives lies in its piece, a good chunk's head reads alone, a series
//! timeline builds from the heads and a track's range hash folds from the index or the chunks, the same from both for a
//! piece that verifies; a track's pages read alone hold what their rows say and together its entries; index blocks
//! built from the input read back equal, a final one also track by track from its head and page by page from its rows,
//! with this build's row lengths or a later writer's longer ones.
use ww_tape::ItemNum;
use ww_tape::TrackId;
use ww_tape::index::{
    IndexBlock, IndexEntry, IndexHead, IndexKind, KeptFacts, ListKey, RowLens, STATE_TRACK_ID,
    StretchRow, TrackStretches, index_len_as, write_index_as,
};
use ww_tape::piece::{CloseBlock, PieceHeadBlock};
use ww_tape::{
    Block, BlockKind, IndexError, KEY_HEAD_LEN, KeyId, Layout, Medium, OpenOptions, OwnerId,
    PieceInfo, Ratio64, ReadError, STATE_KEY_LEN_MAX, Tail, TapeReader, TrackHash,
};

/// Entry `e` made a keyed state record's (kind 16) from chunk `c`, valid or not by its bits: a key of `c[1] % 12` bytes, or one
/// past the cap; its head from `c[1..9]`, zero past its end unless bit 3; its length field `second` the key's unless
/// `c[2]` bit 0; a deletion by bit 2. Repeat, range and tile stay as drawn.
fn keyed(e: IndexEntry, c: &[u8; 9]) -> IndexEntry {
    let len = if c[2] & 2 == 0 {
        u32::from(c[1] % 12)
    } else {
        STATE_KEY_LEN_MAX as u32 + u32::from(c[1] & 1)
    };
    let mut head = [0u8; KEY_HEAD_LEN];
    head.copy_from_slice(&c[1..9]);
    if c[0] & 0x08 == 0 {
        head.iter_mut().skip(len as usize).for_each(|b| *b = 0);
    }
    IndexEntry {
        kind: BlockKind::KeyedPuts,
        track_id: STATE_TRACK_ID,
        level: 0,
        second: if c[2] & 1 == 0 { len } else { u32::from(c[2]) },
        key: Some(KeyId {
            head,
            len,
            hash: u64::from_le_bytes(*c.last_chunk::<8>().expect("8 bytes")),
        }),
        deleted: c[0] & 0x04 != 0,
        // a state record's time in all three tick fields; with bit 5 of byte 2 set, apart, as no writer writes it
        first_tick: i64::from(c[3]),
        last_tick: i64::from(c[3]),
        latest_end: i64::from(c[3]) + i64::from(c[2] >> 5 & 1),
        ..e
    }
}

/// Whether `e`'s key and deletion are where a reader takes them: a key on a state record's entry of a block of keyed
/// puts (kind 16) and on no other, marked repeated, of level 0 without a range or a tile, its length field the key's,
/// within the cap, its head zero past it; a deletion only with a key; an entry of kind 16 only with a key.
fn keyed_valid(e: &IndexEntry) -> bool {
    let Some(k) = e.key else {
        return !e.deleted && e.kind != BlockKind::KeyedPuts;
    };
    e.track_id == STATE_TRACK_ID
        && e.kind == BlockKind::KeyedPuts
        && e.repeat
        && e.level == 0
        && e.range.is_none()
        && e.tile.is_none()
        && k.len == e.second
        && (k.len as usize) <= STATE_KEY_LEN_MAX
        && k.head.iter().skip(k.len as usize).all(|b| *b == 0)
}

/// The lists of the head in `data`: each one's entries, page rows and stretches, read from the bytes they name.
fn head_lists(data: &[u8]) {
    if let Ok(len) = IndexBlock::head_len(data)
        && let Ok(head) = IndexBlock::read_head(&data[..len.min(data.len())])
    {
        for t in head.lists() {
            let (from, n) = head.list_range(&t);
            if let Some(bytes) = data.get(from..from.saturating_add(n))
                && let Ok(it) = head.list_entries(&t, bytes)
            {
                it.for_each(drop);
            }
            let (from, n) = head.rows_range(&t);
            if let Some(bytes) = data.get(from..from.saturating_add(n))
                && let Ok(it) = head.page_rows(&t, bytes)
            {
                assert_eq!(it.count(), head.page_count(&t), "a row a page");
            }
            let (from, n) = head.stretches_range(&t);
            if let Some(bytes) = data.get(from..from.saturating_add(n))
                && let Ok(Some(it)) = head.list_stretches(&t, bytes)
            {
                let rows: Vec<_> = it.collect();
                assert!(
                    rows.windows(2).all(|w| w[0].end_item <= w[1].first_item),
                    "stretches ascend apart: {rows:?}"
                );
                assert_eq!(rows.len(), t.stretches as usize, "a row a stretch");
            }
        }
    }
}

/// The first 64 bytes of `data` as a stretch row: one that reads writes back as its bytes.
fn stretch_row(data: &[u8]) {
    if let Some(row) = data.first_chunk::<{ ww_tape::index::STRETCH_LEN }>()
        && let Ok(r) = StretchRow::decode(row)
    {
        assert_eq!(
            r.encode().as_ref(),
            Some(row),
            "a row reads back as its bytes"
        );
    }
}

/// The head of `data` with its rows: every page of every list, read alone, holds what its row says.
fn head_pages(data: &[u8]) {
    if let Ok(ix) = IndexBlock::read_head(data) {
        for t in ix.lists() {
            for (k, row) in ix.pages(&t).enumerate() {
                if let Some((at, n, count)) = ix.page_range(&t, k)
                    && let Some(bytes) = data.get(at..at.saturating_add(n))
                    && let Ok(it) = ix.page_entries(&t, k, bytes)
                {
                    let got: Vec<_> = it.collect();
                    assert_eq!(got.len(), count, "a page holds its entries");
                    assert!(got.iter().all(|e| row_holds(&row, e)), "{row:?}: {got:?}");
                }
            }
        }
    }
}

/// Look at everything the block decoders give for `data`.
pub(crate) fn decode(data: &[u8]) {
    head_lists(data);
    stretch_row(data);
    head_pages(data);
    if let Ok(b) = Block::read(data) {
        if let Ok(ix) = IndexBlock::read(&b) {
            assert_eq!(ix.entries().count(), ix.entry_count());
            // a block that reads holds its stretches: each list's read
            for t in ix.lists() {
                ix.stretches(&t)
                    .expect("the block's rows read")
                    .into_iter()
                    .flatten()
                    .for_each(drop);
            }
            let _ = ix.list(TrackId::new(0), ww_tape::index::ListKey::SERIES);
            ix.track_lists(TrackId::new(0)).for_each(drop);
        }
        if let Ok(f) = CloseBlock::read(&b) {
            let _ = f.close();
            f.tracks().for_each(drop);
        }
        if let Ok(h) = PieceHeadBlock::read(&b) {
            let _ = h.head();
            h.tracks().for_each(drop);
        }
    }
    let _ = Tail::read(data);
}

/// Whether `row` states bounds that hold entry `e`.
fn row_holds(row: &ww_tape::PageRow, e: &IndexEntry) -> bool {
    row.first_item <= e.first_item
        && e.end_item() <= row.end_item
        && row.first_tick <= e.first_tick
        && e.last_tick <= row.last_tick
        && e.latest_end <= row.latest_end
        && e.range
            .is_none_or(|(lo, hi)| row.range.is_some_and(|(a, b)| a <= lo && hi <= b))
}

/// The pages of each track of piece `i`, read alone, hold what their rows say; when every page and the track's list
/// read, the pages hold the list's entries.
fn pages_hold_the_lists(r: &TapeReader<&[u8]>, i: usize) {
    let mut ids: Vec<TrackId> = r
        .entries(i)
        .unwrap_or_default()
        .iter()
        .map(|e| e.track_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids.into_iter().take(8) {
        let Ok(pages) = r.track_pages(i, id) else {
            continue;
        };
        let mut all = Some(Vec::new());
        for page in &pages {
            match r.page_entries(i, page) {
                Ok(got) => {
                    assert_eq!(got.len(), page.count, "a page holds its entries");
                    assert!(
                        got.iter().all(|e| row_holds(&page.row, e)),
                        "a page's row holds each of its entries"
                    );
                    if let Some(all) = &mut all {
                        all.extend(got);
                    }
                }
                Err(_) => all = None,
            }
        }
        if let (Some(mut all), Ok(list)) = (all, r.track_entries(i, id)) {
            rows_say_the_kept(&pages, &all);
            all.sort_by_key(|e| e.offset);
            assert_eq!(all, list, "the pages of track {id} hold its entries");
        }
    }
}

/// Where the rows of a list say its group facts ([KeptFacts::of_rows]), they are those of its entries: `pages` a
/// track's pages, `entries` theirs in page order.
fn rows_say_the_kept(pages: &[ww_tape::reader::IndexPage], entries: &[IndexEntry]) {
    let mut keys: Vec<_> = pages.iter().map(|p| p.key).collect();
    keys.dedup();
    for key in keys {
        let rows: Vec<_> = pages
            .iter()
            .filter(|p| p.key == key)
            .map(|p| p.row)
            .collect();
        let of: Vec<_> = entries
            .iter()
            .filter(|e| ListKey::of(e) == key)
            .copied()
            .collect();
        if let Some(k) = KeptFacts::of_rows(&rows) {
            assert_eq!(
                k,
                KeptFacts::of_entries(&of),
                "the rows of a list say its group facts"
            );
        }
    }
}

/// The pages of piece `i` are each track's pages, by track; each page reads the same from the bytes alone as through
/// the reader, and a final page's span lies within the piece.
fn piece_pages_agree(r: &TapeReader<&[u8]>, i: usize, p: &PieceInfo, data: &[u8]) {
    let Ok(pages) = r.piece_pages(i) else {
        return;
    };
    let mut ids: Vec<TrackId> = pages.iter().map(|p| p.track_id).collect();
    ids.dedup();
    for id in ids.iter().take(8) {
        if let Ok(track) = r.track_pages(i, *id) {
            let of: Vec<_> = pages
                .iter()
                .filter(|p| p.track_id == *id)
                .copied()
                .collect();
            assert_eq!(of, track, "the piece's pages of track {id} are the track's");
        }
    }
    for page in pages.iter().take(64) {
        let alone = page.read_entries(data, p).ok();
        assert_eq!(
            alone,
            r.page_entries(i, page).ok(),
            "a page reads the same alone"
        );
        if let Some((at, n)) = page.span() {
            assert!(
                at.checked_add(n).is_some_and(|end| p.start + end <= p.end),
                "a page's span lies within its piece"
            );
        }
    }
}

/// The entries of piece `i` point within the bytes, a chunk's head reads alone, and a series' timeline holds items.
fn piece_entries(r: &TapeReader<&[u8]>, i: usize, p: &PieceInfo, data: &[u8]) {
    if let Ok(entries) = r.entries(i) {
        let mut series = Vec::new();
        for e in &entries {
            assert!(
                p.start + e.offset < data.len() as u64,
                "an entry points within the bytes"
            );
            let mut buf = vec![];
            let block = r.read_block(i, e, &mut buf);
            let chunk = block
                .as_ref()
                .ok()
                .and_then(|b| b.chunk())
                .map(|c| c.head());
            let mut hbuf = vec![];
            let head = r.read_chunk_head(i, e, &mut hbuf);
            // a whole chunk block that reads has a head that reads alone, the same one, when it is the chunk
            // its entry names; else the index is damaged
            if let Some(c) = chunk {
                let named = e.kind == c.kind
                    && e.track_id == c.track_id
                    && e.number == c.track_number.get()
                    && e.first_item == c.first_item
                    && e.count == u64::from(c.count);
                if named {
                    assert_eq!(head.ok(), Some(c), "a good chunk's head reads alone");
                } else {
                    assert!(
                        matches!(head, Err(ReadError::Index(IndexError::BadEntries))),
                        "a chunk other than its entry names is refused"
                    );
                }
            }
            if e.kind == BlockKind::Series && !series.contains(&e.track_id) {
                series.push(e.track_id);
            }
        }
        for track_id in series {
            if let Ok((t, _)) = r.series_timeline(
                i,
                track_id,
                Ratio64::new(5, 3).expect("5/3 is a valid ratio"),
            ) {
                for s in t.stretches() {
                    assert!(s.first_item < s.end_item, "a span holds an item");
                }
            }
        }
    }
}

pub(crate) fn read(data: &[u8], options: OpenOptions) {
    let Ok(r) = TapeReader::open_with(data, options) else {
        return;
    };
    let mut end = 0;
    for (i, p) in r.pieces().iter().enumerate() {
        assert!(p.start >= end, "pieces follow each other");
        assert!(p.end >= p.start, "a piece ends after it starts");
        assert!(p.end <= data.len() as u64, "a piece ends within the bytes");
        end = p.end;
        piece_entries(&r, i, p, data);
        let _ = r.track_entries(i, TrackId::new(0));
        relations_in_order(&r, i);
        pages_hold_the_lists(&r, i);
        piece_pages_agree(&r, i, p, data);
    }
    let _ = r.chain();
    // the hash of a track's chunks, from the index or, where it doesn't read, from the chunks; never more chunks
    // than blocks fit the bytes
    let ids: Vec<TrackId> = r
        .pieces()
        .iter()
        .enumerate()
        .flat_map(|(i, _)| r.entries(i).unwrap_or_default())
        .map(|e| e.track_id)
        .take(4)
        .collect();
    for id in ids {
        if let Ok(h) = r.range_hash(
            id,
            OwnerId::NONE,
            ItemNum::new(0)..ItemNum::new(u64::MAX),
            TrackHash::START,
        ) {
            assert!(h.read <= h.chunks, "no more chunks read than listed");
            assert!(
                h.chunks <= data.len() as u64 / 36 + 1,
                "no more chunks than the bytes hold"
            );
        }
    }
}

/// A track's chunks whose entries [TapeReader::track_entries] hands out start each range at or above the top of the
/// range before it of their track number, but at a chunk marked a break; a piece that verifies (its relation columns
/// in order) lists no entries that go down unmarked.
fn relations_in_order(r: &TapeReader<&[u8]>, i: usize) {
    let verified = r.verify(i).map(|v| v.holds).is_ok_and(|v| v);
    let mut ids: Vec<TrackId> = r
        .entries(i)
        .unwrap_or_default()
        .iter()
        .map(|e| e.track_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids.into_iter().take(8) {
        match r.track_entries(i, id) {
            Ok(entries) => {
                let mut top = std::collections::BTreeMap::new();
                for e in entries
                    .iter()
                    .filter(|e| e.kind == BlockKind::Events && !e.repeat)
                {
                    if e.relation_break {
                        top.remove(&e.number);
                    }
                    if let Some((lo, hi)) = e.range {
                        let before = top.insert(e.number, hi);
                        assert!(
                            before.is_none_or(|t| lo >= t),
                            "track {id}: a range goes down without a break: {entries:?}"
                        );
                    }
                }
            }
            Err(ReadError::RelationOrder { track_id, .. }) => {
                assert_eq!(track_id, id);
                assert!(
                    !verified,
                    "a verified piece lists track {id} out of relation order"
                );
            }
            Err(_) => {}
        }
    }
}

/// A piece that [TapeReader::verify] passes folds a track to the same hash from its index as from its chunks walked
/// with the final index made unreadable, where the walk explains every byte and finds the chunks the index lists.
fn index_folds_as_the_walk(data: &[u8]) {
    let Ok(r) = TapeReader::open(data) else {
        return;
    };
    let ([p], Ok(true)) = (r.pieces(), r.verify(0).map(|v| v.holds)) else {
        return;
    };
    let Some(at) = p
        .close
        .as_ref()
        .and_then(|(f, _)| f.final_index)
        .and_then(|a| usize::try_from(p.start.saturating_add(a)).ok())
    else {
        return;
    };
    let mut walked = data.to_vec();
    // a byte of the final index's head: its CRC fails, the reader walks the chunks
    let Some(byte) = walked.get_mut(at.saturating_add(40)) else {
        return;
    };
    *byte ^= 1;
    let Ok(w) = TapeReader::open(&walked[..]) else {
        return;
    };
    let mut ids: Vec<TrackId> = r
        .entries(0)
        .unwrap_or_default()
        .iter()
        .map(|e| e.track_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids.into_iter().take(4) {
        let fold = |r: &TapeReader<&[u8]>| {
            r.range_hash(
                id,
                OwnerId::NONE,
                ItemNum::new(0)..ItemNum::new(u64::MAX),
                TrackHash::START,
            )
        };
        if let (Ok(a), Ok(b)) = (fold(&r), fold(&w))
            && b.skipped == 0
            && a.skipped == 0
            && a.chunks == b.chunks
        {
            assert_eq!(
                (a.hash, a.items),
                (b.hash, b.items),
                "a verified piece folds track {id} from its index as from its chunks"
            );
        }
    }
}

/// Whether [write_index] takes `entries` of an index of `kind`: it refuses an entry whose end passes a u64, a range
/// that decreases or sits on no chunk's entry, a level on an events chunk's or past GRID_OVERVIEW_LEVELS_MAX on a
/// series chunk's, and in a final index a track whose blocks overlap (only a state record's entries share a block).
fn entries_valid(entries: &[IndexEntry], kind: IndexKind) -> bool {
    entries.iter().all(|e| {
        e.offset.checked_add(u64::from(e.len)).is_some()
            && e.range.is_none_or(|(lo, hi)| {
                lo <= hi && matches!(e.kind, BlockKind::Events | BlockKind::Series)
            })
            && (e.tile.is_none() || (e.kind == BlockKind::Series && e.range.is_none()))
            && match e.kind {
                BlockKind::Events => e.level == 0,
                BlockKind::Series => e.level <= ww_tape::grid::GRID_OVERVIEW_LEVELS_MAX,
                _ => true,
            }
    }) && entries.iter().all(keyed_valid)
        && entries.iter().all(|e| {
            e.state().is_none() || (e.first_tick == e.last_tick && e.last_tick == e.latest_end)
        })
        && (kind == IndexKind::Checkpoint || track_blocks_apart(entries))
}

/// Whether the blocks of each track of `entries` don't overlap, whatever list each is in; but a state record's
/// entry given again.
fn track_blocks_apart(entries: &[IndexEntry]) -> bool {
    let mut by_offset = entries.to_vec();
    by_offset.sort_by_key(|e| (e.track_id, e.offset));
    by_offset.windows(2).all(|w| {
        w[0].track_id != w[1].track_id
            || w[0].offset.saturating_add(u64::from(w[0].len)) <= w[1].offset
            || (w[0].offset == w[1].offset
                && w[0].len == w[1].len
                && w[0].track_id == ww_tape::index::STATE_TRACK_ID)
    })
}

/// Index entries made from `rest`, 9 bytes each: track u8, offset u64.
fn entries_of(rest: &[u8]) -> Vec<IndexEntry> {
    rest.as_chunks::<9>()
        .0
        .iter()
        .map(|c| {
            let e = IndexEntry {
                offset: u64::from_le_bytes(c[1..9].try_into().expect("8 bytes sliced")),
                // a header and a CRC at least, as write_index takes
                len: u32::from(c[0]) + 36,
                kind: BlockKind::from_u8(c[0]),
                level: c[0],
                tree: 0,
                track_id: TrackId::new(u64::from(c[0] % 5)),
                number: c[0].into(),
                second: 0,
                first_item: ItemNum::new(0),
                count: 1,
                first_tick: -1,
                last_tick: 1,
                latest_end: 2,
                repeat: c[0] & 0x80 != 0,
                unhashed: false,
                relation_break: false,
                grid_start: false,
                unit: ww_tape::UnitHash::NONE,
                // a chunk's range relation, both values round-tripped; one that decreases or sits on another kind is refused
                range: (c[0] & 0x40 != 0).then(|| {
                    (
                        u64::from(c[2]),
                        u64::from_le_bytes(c[1..9].try_into().expect("8 bytes sliced")),
                    )
                }),
                // a grid chunk's tile number; one beside a range or on another kind is refused
                tile: (c[0] & 0x20 != 0).then(|| {
                    u128::from(u64::from_le_bytes(
                        c[1..9].try_into().expect("8 bytes sliced"),
                    ))
                    .wrapping_shl(u32::from(c[0]))
                }),
                key: None,
                // a deletion on an entry without a key is refused
                deleted: c[0] & 0x1c == 0x0c,
            };
            if c[0] & 0x10 != 0 { keyed(e, c) } else { e }
        })
        .collect()
}

pub fn index(data: &[u8]) {
    decode(data);
    read(data, OpenOptions::default());
    index_folds_as_the_walk(data);
    // as a raw medium with the gap rules of an SD card: walked forward, gaps read past
    read(
        data,
        OpenOptions {
            medium: Medium::Raw,
            layout: Some(Layout::UNALIGNED.on_sd_card()),
            ..OpenOptions::default()
        },
    );
    // index blocks of entries made from the input: [final?][entries of 9 bytes: track u8, offset u64]
    let Some((&flag, rest)) = data.split_first() else {
        return;
    };
    let mut entries = entries_of(rest);
    let kind = if flag & 1 == 1 {
        entries.sort_by_key(|e| (e.track_id, e.offset));
        entries.dedup_by_key(|e| (e.track_id, e.offset));
        // each track's lists, by kind, tree and level, each in file order
        entries.sort_by_key(IndexEntry::list);
        IndexKind::Final
    } else {
        IndexKind::Checkpoint
    };
    let head = IndexHead {
        kind,
        self_offset: u64::from(flag),
        prev: (flag & 2 == 2).then_some(7),
        // pages of 1 to 4 entries: a track over several
        page_entries: 1 + u32::from((flag >> 2) & 3),
    };
    // with flag bit 4, a final index states the stretches of each track's series chunks of level 0, all on one grid
    let stretched = match kind {
        IndexKind::Final if flag & 0x10 != 0 => stretches_of(&entries),
        _ => vec![],
    };
    let stretches: Vec<_> = stretched
        .iter()
        .map(|(track_id, rows)| TrackStretches {
            track_id: *track_id,
            rows,
        })
        .collect();
    // a row of no samples, or of a grid past its first, doesn't read back
    let rows_valid = stretched.iter().flat_map(|(_, rows)| rows).all(|r| {
        r.encode()
            .and_then(|b| StretchRow::decode(&b).ok())
            .is_some_and(|d| d == *r)
    });
    // with flag bit 5, rows of a later writer: each a few bytes longer, the bytes past this build's fields set
    let lens = if flag & 0x20 != 0 {
        let w = RowLens::WRITTEN;
        RowLens {
            dir_at: w.dir_at + 4,
            entry: w.entry + 3,
            list: w.list + 5,
            page: w.page + 1,
            stretch: w.stretch + 7,
            fill: flag,
        }
    } else {
        RowLens::WRITTEN
    };
    let mut buf = vec![0u8; index_len_as(&head, &entries, &stretches, &lens)];
    let valid = entries_valid(&entries, kind) && rows_valid;
    let n = match write_index_as(
        &mut buf,
        ww_tape::BlockId::new(ww_tape::SessionTag::writable(1), 1),
        &head,
        &entries,
        &stretches,
        &[],
        &lens,
    ) {
        Ok(n) if valid => n,
        Err(ww_tape::IndexError::Invalid(_)) if !valid => return,
        r => unreachable!("write_index gave {r:?} for entries that are valid: {valid}"),
    };
    let b = Block::read(&buf[..n]).expect("written good");
    let ix = IndexBlock::read(&b).expect("an index");
    assert_eq!(ix.entries().collect::<Vec<_>>(), entries);
    assert_eq!(
        (ix.kind(), ix.self_offset(), ix.prev()),
        (kind, head.self_offset, head.prev)
    );
    let len = IndexBlock::head_len(&buf[..ww_tape::index::HEAD_LEN_PREFIX]).expect("a head");
    let only = IndexBlock::read_head(&buf[..len]).expect("a head");
    let mut again = vec![];
    for t in only.lists() {
        let (from, n) = only.list_range(&t);
        again.extend(
            only.list_entries(&t, &buf[from..from + n])
                .expect("good entries"),
        );
    }
    if kind == IndexKind::Final {
        assert_eq!(again, entries);
        // and page by page, each row holding its entries
        let mut paged = vec![];
        for t in only.lists() {
            let (from, n) = only.rows_range(&t);
            let rows: Vec<_> = only
                .page_rows(&t, &buf[from..from + n])
                .expect("good rows")
                .collect();
            assert_eq!(rows, ix.pages(&t).collect::<Vec<_>>());
            for (k, row) in rows.into_iter().enumerate() {
                let (at, n, _) = ix.page_range(&t, k).expect("a page of the list");
                let got: Vec<_> = ix
                    .page_entries(&t, k, &buf[at..at + n])
                    .expect("good entries")
                    .collect();
                assert!(got.iter().all(|e| row_holds(&row, e)), "{row:?}: {got:?}");
                paged.extend(got);
            }
        }
        assert_eq!(paged, entries);
        stretches_read_back(&ix, &only, &buf, &entries, &stretched);
    }
}

/// Each track's stretches in final index `ix` written from `entries` and `stretched` into `buf`, as given, read
/// whole and from the head alone (`only`); none stated for a track of series chunks given none.
fn stretches_read_back(
    ix: &IndexBlock<'_>,
    only: &IndexBlock<'_>,
    buf: &[u8],
    entries: &[IndexEntry],
    stretched: &[(TrackId, Vec<StretchRow>)],
) {
    for t in ix.lists() {
        let given = stretched.iter().find(|(id, _)| *id == t.track_id);
        let stated = ix
            .stretches(&t)
            .expect("good rows")
            .map(Iterator::collect::<Vec<_>>);
        let (from, n) = only.stretches_range(&t);
        let read = only
            .list_stretches(&t, &buf[from..from + n])
            .expect("good rows")
            .map(Iterator::collect::<Vec<_>>);
        assert_eq!(stated, read);
        // only the list of series chunks of level 0 states stretches; every other states none
        if !t.key.is_stretched() {
            assert_eq!(stated, Some(vec![]), "{t:?}");
            continue;
        }
        match given {
            Some((_, rows)) => assert_eq!(stated.as_ref(), Some(rows)),
            None => assert_eq!(
                stated.is_some(),
                !entries
                    .iter()
                    .any(|e| e.track_id == t.track_id && stretched_entry(e))
            ),
        }
    }
}

/// Whether `e` is a series chunk of level 0, whose samples a stretch holds.
fn stretched_entry(e: &IndexEntry) -> bool {
    e.kind == BlockKind::Series && e.level == 0
}

/// The stretches of each track of `entries` (sorted by track) with series chunks of level 0, all on one grid.
fn stretches_of(entries: &[IndexEntry]) -> Vec<(TrackId, Vec<StretchRow>)> {
    let grid = ww_tape::series::SeriesGrid::start(0, 0, exact_units::Magnitude::ONE);
    let mut out = vec![];
    for track in entries.chunk_by(|a, b| a.track_id == b.track_id) {
        let mut chunks: Vec<_> = track.iter().filter(|e| stretched_entry(e)).collect();
        chunks.sort_by_key(|e| e.first_item);
        let mut rows = vec![];
        for e in &chunks {
            assert!(
                StretchRow::merge(&mut rows, StretchRow::of_entry(e, grid)),
                "one grid"
            );
        }
        if let Some(e) = chunks.first() {
            out.push((e.track_id, rows));
        }
    }
    out
}
