//! Index, close, piece head and tail blocks: an index's entry offset, directory, self and previous offsets, entry
//! length and entries (flags, range pair, unit hash, a keyed state record's key length, head and hash among them;
//! entries shorter than [ENTRY_LEN]; a final index's page rows and stretch rows; rows and a fixed part longer than
//! [RowLens::WRITTEN], as a later writer writes them, and lengths stated shorter); a close's offsets and track
//! ranges; a piece head's tracks and integrity level; a tail's piece length and close offset.

use ww_tape::ItemNum;

use super::{
    Draw, Field, HEADER_FIELDS, LEN_FIELD, SESSION, crc32c, get, hit, hit_some, put, seal, span,
};
use ww_tape::TrackId;
use ww_tape::TrackNum;
use ww_tape::index::{
    CHECKPOINT_ENTRIES_MAX, DIR_AT, ENTRY_LEN, INDEX_LEN_MAX, INDEX_PAGE_ENTRIES_MAX, IndexEntry,
    IndexHead, IndexKind, LIST_LEN, PAGE_LEN, PageRow, RowLens, STATE_TRACK_ID, STRETCH_LEN,
    StretchRow, TrackStretches, index_len_as, write_index_as,
};
use ww_tape::piece::{
    Close, CloseReason, ContentHash, EndedRange, HOLE_CLOSE_VERSION, OwnerId, PieceHead, PieceId,
    PieceIdent, REMOVED_HOLES_MAX, REMOVED_PIECES_MAX, RemovedHole, SHORT_CLOSE_VERSION,
    ShortClose, TAIL_LEN, Tail, TrackHash, TrackRange, TrackStart, close_len, piece_head_len_with,
    write_close, write_piece_head_with,
};
use ww_tape::{BlockId, BlockKind, KeyId, MAX_BLOCK_LEN, STATE_KEY_LEN_MAX, SessionTag};

/// Where index block `b`'s directory starts and how long its entries and rows are, as its head states them; a
/// length of 0 taken as 1.
#[derive(Clone, Copy)]
struct Layout {
    dir_at: usize,
    entry: usize,
    list: usize,
    page: usize,
    stretch: usize,
}

fn layout(b: &[u8]) -> Layout {
    let len = |at| (get(b, at, 2) as usize).max(1);
    Layout {
        dir_at: get(b, 64, 2) as usize,
        entry: len(58),
        list: len(66),
        page: len(68),
        stretch: len(70),
    }
}

/// A row length field's draws: none, one short of this build's, this build's, a later writer's and the most.
const fn row_len_draws(n: usize) -> [u64; 5] {
    [0, n as u64 - 1, n as u64, n as u64 + 8, u16::MAX as u64]
}
const ENTRY_LEN_DRAWS: [u64; 5] = row_len_draws(ENTRY_LEN);
const DIR_AT_DRAWS: [u64; 5] = row_len_draws(DIR_AT);
const LIST_LEN_DRAWS: [u64; 5] = row_len_draws(LIST_LEN);
const PAGE_LEN_DRAWS: [u64; 5] = row_len_draws(PAGE_LEN);
const STRETCH_LEN_DRAWS: [u64; 5] = row_len_draws(STRETCH_LEN);

/// The fixed fields of an index head after the block header.
const INDEX_FIELDS: [Field<'static>; 12] = [
    Field::new(32, 4, &[INDEX_LEN_MAX as u64]),
    Field::new(36, 4, &[CHECKPOINT_ENTRIES_MAX as u64]),
    Field::new(40, 8, &[MAX_BLOCK_LEN as u64]),
    Field::new(48, 8, &[u64::MAX]),
    // the kind: final, the first later kind, the last
    Field::new(56, 1, &[1, 2, 0xff]),
    // flags this build doesn't know
    Field::new(57, 1, &[0xff]),
    Field::new(58, 2, &ENTRY_LEN_DRAWS),
    Field::new(64, 2, &DIR_AT_DRAWS),
    Field::new(66, 2, &LIST_LEN_DRAWS),
    Field::new(68, 2, &PAGE_LEN_DRAWS),
    Field::new(70, 2, &STRETCH_LEN_DRAWS),
    // entries per page: none, the cap and past it
    Field::new(
        60,
        4,
        &[
            0,
            INDEX_PAGE_ENTRIES_MAX as u64,
            INDEX_PAGE_ENTRIES_MAX as u64 + 1,
        ],
    ),
];

/// Entry flag values a draw favours: repeat, range, unhashed ([ww_tape::index::ENTRY_UNHASHED]), relation break,
/// keyed and repeat, keyed without repeat, a deletion without a key, a keyed deletion, every bit.
const ENTRY_FLAGS: &[u64] = &[
    1,
    2,
    ww_tape::index::ENTRY_UNHASHED as u64,
    8,
    0x21,
    0x20,
    0x40,
    0x61,
    0xFF,
];

/// The fields of an index entry starting at `at`.
pub(crate) fn entry_fields(at: usize) -> [Field<'static>; 17] {
    [
        Field::new(at, 8, &[MAX_BLOCK_LEN as u64]),
        Field::new(at + 8, 4, &[MAX_BLOCK_LEN as u64]),
        Field::new(at + 12, 1, &[3, 4, 6, 7, 9]),
        Field::new(
            at + 13,
            1,
            &[
                ww_tape_summary::NODE_SHIFT_MAX as u64,
                ww_tape::grid::GRID_OVERVIEW_LEVELS_MAX as u64,
            ],
        ),
        Field::new(at + 14, 1, &[1, 2]),
        Field::new(at + 15, 1, ENTRY_FLAGS),
        Field::new(at + 16, 8, &[]),
        Field::new(at + 24, 4, &[]),
        // a keyed entry's key length, at the cap and past it
        Field::new(
            at + 28,
            4,
            &[8, 9, STATE_KEY_LEN_MAX as u64, STATE_KEY_LEN_MAX as u64 + 1],
        ),
        Field::new(at + 32, 8, &[]),
        Field::new(at + 40, 8, &[]),
        Field::new(at + 48, 8, &[]),
        Field::new(at + 56, 8, &[]),
        Field::new(at + 64, 8, &[]),
        // the range pair, low above high among the draws; a keyed entry's key head and hash
        Field::new(at + 72, 8, &[u64::MAX]),
        Field::new(at + 80, 8, &[0]),
        Field::new(at + 88, 8, &[]),
    ]
}

/// Compute an index block's CRCs again from what its head says: the page rows and CRC of each track whose entries
/// changed, each track's rows and stretches CRCs, the head CRC and the block CRC; a head whose offsets don't fit
/// keeps its old CRCs there. A page row hit alone stays, under a good rows CRC, so a reader meets a row that doesn't
/// match its entries; a stretch row hit stays under a good stretches CRC.
pub(crate) fn reseal_index(b: &mut [u8]) {
    let entries_at = get(b, 32, 4) as usize;
    let tracks = get(b, 36, 4) as usize;
    let l = layout(b);
    let entry_len = l.entry;
    let paged = get(b, 56, 1) == IndexKind::Final.to_u8().into();
    let page_entries = if paged { get(b, 60, 4) as usize } else { 0 };
    let dir_end = l.dir_at.saturating_add(tracks.saturating_mul(l.list));
    if dir_end <= entries_at && dir_end <= b.len() {
        // the stretch rows follow every list's page rows
        let stretches_at = page_rows_end(b, &l, tracks, page_entries);
        for t in 0..tracks {
            let at = l.dir_at + t * l.list;
            let first = get(b, at + 16, 4) as usize;
            let count = get(b, at + 20, 4) as usize;
            let from = first
                .checked_mul(entry_len)
                .and_then(|o| o.checked_add(entries_at));
            let to = count
                .checked_mul(entry_len)
                .zip(from)
                .and_then(|(n, f)| n.checked_add(f));
            if let Some(entries) = from.zip(to).and_then(|(f, t)| span(b, f, t)) {
                let crc = crc32c(&[entries]);
                if paged && crc != get(b, at + 24, 4) as u32 {
                    let first_page = get(b, at + 28, 4) as usize;
                    let rows = page_rows(entries, entry_len, page_entries);
                    let pages = dir_end;
                    for (j, row) in rows.iter().enumerate() {
                        let to = first_page
                            .checked_add(j)
                            .and_then(|k| k.checked_mul(l.page))
                            .and_then(|o| o.checked_add(pages));
                        // the row's own fields; a later writer's bytes past them stay
                        if let Some(r) = to.and_then(|r| b.get_mut(r..r + PAGE_LEN)) {
                            r.copy_from_slice(row);
                        }
                    }
                }
                put(b, at + 24, 4, u64::from(crc));
            }
            if !paged {
                continue;
            }
            let first_page = get(b, at + 28, 4) as usize;
            let count = get(b, at + 20, 4) as usize;
            let pages = count.div_ceil(page_entries.max(1));
            let rows_at = first_page
                .checked_mul(l.page)
                .and_then(|o| o.checked_add(dir_end));
            let rows_end = pages
                .checked_mul(l.page)
                .zip(rows_at)
                .and_then(|(n, f)| n.checked_add(f));
            if let Some(rows) = rows_at.zip(rows_end).and_then(|(f, t)| span(b, f, t)) {
                let crc = crc32c(&[rows]);
                put(b, at + 32, 4, u64::from(crc));
            }
            let first_stretch = get(b, at + 40, 4) as usize;
            let n = get(b, at + 44, 4) as usize;
            let from = first_stretch
                .checked_mul(l.stretch)
                .and_then(|o| o.checked_add(stretches_at));
            let to = n
                .checked_mul(l.stretch)
                .zip(from)
                .and_then(|(n, f)| n.checked_add(f));
            if let Some(rows) = from.zip(to).and_then(|(f, t)| span(b, f, t)) {
                let crc = crc32c(&[rows]);
                put(b, at + 48, 4, u64::from(crc));
            }
        }
    }
    if let (Some(a), Some(c)) = (span(b, 0, 28), span(b, 32, dir_end)) {
        let crc = crc32c(&[a, c]);
        b[28..32].copy_from_slice(&crc.to_le_bytes());
    }
    seal(b);
}

/// Where the page rows of a paged index's `tracks` lists end, each list's count read from its directory row, for a
/// directory that fits in `b`; its end else.
fn page_rows_end(b: &[u8], l: &Layout, tracks: usize, page_entries: usize) -> usize {
    let dir_end = l.dir_at.saturating_add(tracks.saturating_mul(l.list));
    if dir_end > b.len() {
        return dir_end;
    }
    (0..tracks)
        .map(|t| (get(b, l.dir_at + t * l.list + 20, 4) as usize).div_ceil(page_entries.max(1)))
        .fold(0usize, usize::saturating_add)
        .saturating_mul(l.page)
        .saturating_add(dir_end)
}

/// The page rows of a track's entries, `page_entries` a page; none for a checkpoint's 0.
fn page_rows(entries: &[u8], entry_len: usize, page_entries: usize) -> Vec<[u8; PAGE_LEN]> {
    let page_len = page_entries.saturating_mul(entry_len);
    if page_len == 0 {
        return Vec::new();
    }
    entries
        .chunks(page_len)
        .map(|page| PageRow::of_entries(page, entry_len).encode())
        .collect()
}

/// Entries of blocks drawn from the input, sorted by track for a final index.
fn entries(d: &mut Draw<'_>, n: usize, sorted: bool) -> Vec<IndexEntry> {
    let mut entries: Vec<IndexEntry> = (0..n)
        .map(|i| {
            let kind = [
                BlockKind::Events,
                BlockKind::Series,
                BlockKind::Summary,
                BlockKind::Records,
            ][d.below(4)];
            let range = matches!(kind, BlockKind::Events | BlockKind::Series)
                .then(|| {
                    let lo = u64::from(d.u8());
                    (lo, lo + (u64::from(d.u8()) << 8))
                })
                .filter(|_| d.bool());
            // a grid chunk's tile number, any bits: the index carries it as written
            let tile = (kind == BlockKind::Series && range.is_none() && d.bool())
                .then(|| u128::from(d.u16()) << (d.u8() % 112));
            let e = IndexEntry {
                offset: 64 * i as u64 + u64::from(d.u8()),
                len: 36 + u32::from(d.u8()),
                kind,
                // an overview level only on a grid chunk's entry, beside its tile number
                level: {
                    let level = d.u8() % 3;
                    match (kind, tile) {
                        (BlockKind::Events, _) | (BlockKind::Series, None) => 0,
                        _ => level,
                    }
                },
                // a summary tree only on a summary's entry: every other kind's list is of tree 0
                tree: {
                    let tree = d.u8() % 3;
                    if kind.is_summary() { tree } else { 0 }
                },
                track_id: TrackId::new(u64::from(d.u8() % 4)),
                number: u32::from(d.u8() % 4),
                second: u32::from(d.u8() % 4),
                first_item: ItemNum::new(u64::from(d.u16())),
                count: 1 + u64::from(d.u8()),
                first_tick: i64::from(d.u16() as i16),
                last_tick: i64::from(i16::MAX) + i64::from(d.u8()),
                latest_end: i64::from(i16::MAX) + 256 + i64::from(d.u8()),
                repeat: d.bool(),
                relation_break: false,
                grid_start: false,
                unit: ww_tape::UnitHash([d.u8(); 32]),
                unhashed: false,
                range,
                tile,
                key: None,
                deleted: false,
            };
            // a third of the record blocks' entries are keyed state records'
            if kind == BlockKind::Records && d.below(3) == 0 {
                keyed_entry(d, e)
            } else {
                e
            }
        })
        .collect();
    if sorted {
        entries.sort_by_key(|e| (e.track_id, e.offset));
        entries.dedup_by_key(|e| (e.track_id, e.offset));
        // a final index lists a track's blocks without overlap: each block moves past the one before it
        for i in 1..entries.len() {
            let (before, rest) = entries.split_at_mut(i);
            let (p, e) = (&before[i - 1], &mut rest[0]);
            if p.track_id == e.track_id {
                e.offset = e.offset.max(p.offset + u64::from(p.len));
            }
        }
        // each track's lists, by kind, tree and level, each in file order
        entries.sort_by_key(IndexEntry::list);
    }
    entries
}

/// Entry `e` made a keyed state record's, as a writer writes one: of level 0, marked repeated, its key of up to 12
/// bytes drawn from the input, at times a deletion.
fn keyed_entry(d: &mut Draw<'_>, e: IndexEntry) -> IndexEntry {
    let key: Vec<u8> = (0..d.below(13)).map(|_| d.u8()).collect();
    let key = KeyId::of(&key).expect("a key of at most 12 bytes");
    IndexEntry {
        kind: BlockKind::KeyedPuts,
        track_id: STATE_TRACK_ID,
        level: 0,
        second: key.len,
        repeat: true,
        key: Some(key),
        deleted: d.bool(),
        // a state record's time in all three tick fields
        first_tick: e.first_tick,
        last_tick: e.first_tick,
        latest_end: e.first_tick,
        ..e
    }
}

/// A checkpoint or final index block of entries drawn from the input.
pub(crate) fn index_block(
    d: &mut Draw<'_>,
    id: BlockId,
    kind: IndexKind,
    entries: &[IndexEntry],
) -> Vec<u8> {
    index_block_as(d, id, kind, entries, &RowLens::WRITTEN)
}

/// [index_block] with rows `lens` long.
fn index_block_as(
    d: &mut Draw<'_>,
    id: BlockId,
    kind: IndexKind,
    entries: &[IndexEntry],
    lens: &RowLens,
) -> Vec<u8> {
    let head = IndexHead {
        kind,
        self_offset: u64::from(d.u16()),
        prev: d.bool().then_some(u64::from(d.u8())),
        // pages of 1 to 8 entries, a track over several, and at most 3 pages a track: rows stay within 1.5 KiB
        page_entries: (1 + u32::from(d.u8() % 8)).max(entries.len().div_ceil(3) as u32),
    };
    // a final index at times states its series tracks' stretches, each track on a grid of its own
    let stretched = match kind {
        IndexKind::Final if d.bool() => stretches_of(d, entries),
        _ => Vec::new(),
    };
    let stretches: Vec<_> = stretched
        .iter()
        .map(|(track_id, rows)| TrackStretches {
            track_id: *track_id,
            rows,
        })
        .collect();
    let mut buf = vec![0u8; index_len_as(&head, entries, &stretches, lens)];
    let n =
        write_index_as(&mut buf, id, &head, entries, &stretches, &[], lens).expect("a valid index");
    buf.truncate(n);
    buf
}

/// The stretches of each track of `entries` (sorted by track) with series chunks of level 0, each track's on a grid
/// drawn from the input: first at sample 0, at a tick and a scale of 1 or 10^-3.
fn stretches_of(d: &mut Draw<'_>, entries: &[IndexEntry]) -> Vec<(TrackId, Vec<StretchRow>)> {
    let mut out = Vec::new();
    for track in entries.chunk_by(|a, b| a.track_id == b.track_id) {
        let mut chunks: Vec<_> = track
            .iter()
            .filter(|e| e.kind == BlockKind::Series && e.level == 0)
            .collect();
        chunks.sort_by_key(|e| e.first_item);
        let scale = if d.bool() {
            exact_units::Magnitude::ONE
        } else {
            exact_units::Magnitude::pow10(-3)
        };
        let grid = ww_tape::series::SeriesGrid::start(0, i64::from(d.u8()), scale);
        let mut rows = Vec::new();
        for e in &chunks {
            let row = StretchRow::of_entry(e, grid);
            assert!(
                StretchRow::merge(&mut rows, row),
                "chunks in sample order on one grid"
            );
        }
        if let Some(e) = chunks.first() {
            out.push((e.track_id, rows));
        }
    }
    out
}

/// Hostile values over an index block's head, directory or entries.
pub(crate) fn hit_index(d: &mut Draw<'_>, b: &mut [u8]) {
    let tracks = get(b, 36, 4) as usize;
    let entries = get(b, 12, 4) as usize;
    let entries_at = get(b, 32, 4) as usize;
    match d.u8() % 10 {
        9 => hit(d, b, LEN_FIELD),
        1 => {
            let f = HEADER_FIELDS[d.below(HEADER_FIELDS.len())];
            hit(d, b, f);
        }
        2..5 => hit_some(d, b, &INDEX_FIELDS),
        5 | 6 => {
            let l = layout(b);
            let at = l.dir_at + d.below(tracks + 1) * l.list;
            let n = [entries as u64];
            let fields = [
                Field::new(at, 8, &[]),
                // the list's block kind (events, series, summary), summary tree and level, and the byte after
                Field::new(at + 8, 1, &[3, 4, 6, 7, 9]),
                Field::new(at + 9, 1, &[1, 2]),
                Field::new(at + 10, 1, &[1, ww_tape_summary::NODE_SHIFT_MAX as u64]),
                Field::new(at + 11, 1, &[1]),
                // the state track of a state record's list
                Field::new(at + 12, 4, &[1, 2, 0xFFFF_FFFF]),
                Field::new(at + 16, 4, &n),
                Field::new(at + 20, 4, &n),
                Field::new(at + 28, 4, &n),
                // the list's flags (bit 0: stretches stated), first stretch and stretches
                Field::new(at + 36, 4, &[0, 1, 2]),
                Field::new(at + 40, 4, &n),
                Field::new(at + 44, 4, &n),
                // a later writer's bytes past the list's fields, which a reader doesn't read
                Field::new(at + LIST_LEN, 4, &[]),
            ];
            hit_some(d, b, &fields);
        }
        7 => {
            // a page row's fields: its CRC, flags, items, ticks, latest end and range
            let l = layout(b);
            let dir_end = l.dir_at + tracks * l.list;
            let rows = entries_at.saturating_sub(dir_end) / l.page;
            let at = dir_end + d.below(rows + 1) * l.page;
            let fields = [
                Field::new(at, 4, &[]),
                Field::new(at + 4, 4, &[0, 1, 2]),
                Field::new(at + 8, 8, &[0, u64::MAX]),
                Field::new(at + 16, 8, &[0, u64::MAX]),
                Field::new(at + 24, 8, &[]),
                Field::new(at + 32, 8, &[]),
                Field::new(at + 40, 8, &[]),
                Field::new(at + 48, 8, &[]),
                Field::new(at + 56, 8, &[]),
            ];
            hit_some(d, b, &fields);
        }
        8 => {
            // a stretch row's fields: its samples, ticks, grid, scale length, scale and padding
            let l = layout(b);
            let page_entries = get(b, 60, 4) as usize;
            let rows_at = page_rows_end(b, &l, tracks, page_entries);
            let rows = entries_at.saturating_sub(rows_at) / l.stretch;
            let at = rows_at.saturating_add(d.below(rows + 1) * l.stretch);
            let fields = [
                Field::new(at, 8, &[0, u64::MAX]),
                Field::new(at + 8, 8, &[0, u64::MAX]),
                Field::new(at + 16, 8, &[]),
                Field::new(at + 24, 8, &[]),
                Field::new(at + 32, 8, &[u64::MAX]),
                Field::new(at + 40, 8, &[]),
                Field::new(at + 48, 1, &[0, 15, 16, 255]),
                Field::new(at + 49, 7, &[]),
                Field::new(at + 56, 8, &[]),
            ];
            hit_some(d, b, &fields);
        }
        _ => {
            let at = entries_at + d.below(entries + 1) * layout(b).entry;
            hit_some(d, b, &entry_fields(at));
        }
    }
}

fn ident(d: &mut Draw<'_>) -> PieceIdent {
    PieceIdent {
        id: PieceId([d.u8() | 1; 16]),
        owner: OwnerId([d.u8(); 32]),
        seq: u64::from(d.u8()),
    }
}

/// A close record of tracks drawn from the input, naming `offsets` (checkpoint, final index).
pub(crate) fn close_block(
    d: &mut Draw<'_>,
    id: BlockId,
    offsets: [Option<u64>; 2],
    hash: ContentHash,
) -> Vec<u8> {
    let tracks: Vec<TrackRange> = (0..d.below(3))
        .map(|t| TrackRange {
            track_id: TrackId::new(t as u64 + 1),
            track_number: TrackNum::new(t as u32 + 1),
            chunks: u32::from(d.u8()),
            first_item: ItemNum::new(u64::from(d.u16())),
            items: u64::from(d.u16()),
            first_tick: i64::from(d.u8()),
            last_tick: 300,
            latest_end: 400,
            owner: OwnerId([d.u8(); 32]),
            hash: TrackHash([d.u8(); 32]),
            records: u64::from(d.u16()),
            incomplete: d.bool(),
        })
        .collect();
    let mut close = Close {
        reason: CloseReason::Closed,
        hash,
        checkpoint: offsets[0],
        final_index: offsets[1],
        // a later kind, as a close of a final index names it
        final_unknown: offsets[1].and(Some(d.u8())).filter(|k| *k != 1),
        prev: None,
        summary: None,
        ident: d.bool().then(|| ident(d)),
        next: None,
        unlisted_keys_unknown: false,
        short: None,
    };
    let mut seq = 0u64;
    let holes = d.bool();
    let removed: Vec<RemovedHole> = (0..d.below(4))
        .map(|_| {
            seq += 1 + u64::from(d.u8() % 3);
            let first = seq;
            let first_id = PieceId([d.u8() | 1; 16]);
            // one piece, or a hole of up to 2^40
            let more = if holes {
                [0, 1, 2, 1 << 40][d.below(4)]
            } else {
                0
            };
            seq += more;
            RemovedHole {
                first,
                last: seq,
                first_id,
                last_id: if more == 0 {
                    first_id
                } else {
                    PieceId([d.u8() | 1; 16])
                },
                last_hash: ContentHash([d.u8(); 32]),
            }
        })
        .collect();
    // 2 tracks, 3 removed rows and the most padding make a close of 1020 bytes: a builder's block stays within 1 KiB
    let mut padding: usize = [0, 1, 384][d.below(3)];
    if d.bool() {
        // a short close: what it rests on lies at or before the close it names
        let prev = u64::from(d.u16());
        close.prev = Some(prev);
        close.short = Some(ShortClose {
            base: prev.saturating_sub(u64::from(d.u8())),
            number: 1 + u32::from(d.u8()),
            tracks: tracks.len() as u32 + u32::from(d.u8()),
        });
        padding = padding.saturating_sub(SHORT_LEN);
    }
    let short = if close.short.is_some() { SHORT_LEN } else { 0 };
    if removed.iter().any(|h| h.first != h.last) {
        // each row is 24 bytes longer
        padding = padding.saturating_sub(removed.len() * 24);
    }
    let mut buf = vec![0u8; close_len(tracks.len(), &removed) + short + padding];
    debug_assert!(buf.len() <= 1024, "a close of {} bytes", buf.len());
    let n = write_close(&mut buf, id, &close, (&tracks, &removed), padding).expect("a valid close");
    buf.truncate(n);
    buf
}

/// Bytes a short close holds before its rows: its base, number and count of tracks.
const SHORT_LEN: usize = 16;

/// Whether the close record `block` is a short one, by its version byte.
pub(crate) fn is_short(block: &[u8]) -> bool {
    match block.get(4) {
        Some(&SHORT_CLOSE_VERSION) => true,
        Some(&HOLE_CLOSE_VERSION) => get(block, 168, 4) & 4 != 0,
        _ => false,
    }
}

/// The length of a removed row of the close record `block`, by its version byte.
pub(crate) fn removed_row_len(block: &[u8]) -> usize {
    match block.get(4) {
        Some(&HOLE_CLOSE_VERSION) => 80,
        _ => 56,
    }
}

/// The fields of a close record, `short` or not, with `tracks` and `removed` rows of removed pieces, each of the length
/// that comes with their count.
pub(crate) fn close_fields<'c>(
    d: &mut Draw<'_>,
    short: bool,
    (tracks, (removed, row_len)): (usize, (usize, usize)),
    len: &'c [u64],
) -> Vec<Field<'c>> {
    let rows_at = 192 + if short { SHORT_LEN } else { 0 };
    let caps: &'static [u64] = &[u64::MAX, MAX_BLOCK_LEN as u64];
    let mut f = vec![
        Field::new(32, 1, &[1, 2, 3, 4]),
        Field::new(72, 8, caps),
        Field::new(80, 8, caps),
        Field::new(88, 8, caps),
        Field::new(160, 8, &[]),
        Field::new(168, 4, &[1, 4, 5]),
        Field::new(172, 4, &[4095, 4096, u32::MAX as u64]),
        Field::new(176, 8, caps),
        Field::new(184, 4, &[]),
        Field::new(34, 2, &[0, 128, 135, 137, 0xFFFF]),
        Field::new(36, 2, &[0, 55, 56, 57, 79, 80, 81, 0xFFFF]),
        Field::new(
            188,
            4,
            &[
                REMOVED_HOLES_MAX as u64,
                REMOVED_HOLES_MAX as u64 + 1,
                REMOVED_PIECES_MAX as u64,
                REMOVED_PIECES_MAX as u64 + 1,
                u32::MAX as u64,
            ],
        ),
    ];
    if short {
        f.extend([
            Field::new(192, 8, caps),
            Field::new(200, 4, &[0, 16, u32::MAX as u64]),
            Field::new(204, 4, &[0, u32::MAX as u64]),
        ]);
    }
    // a removed piece's seq: out of order, or one named twice
    let row = rows_at + tracks * 136 + d.below(removed + 1) * row_len;
    f.push(Field::new(row, 8, &[0, 1, u64::MAX]));
    // a hole's last seq: before its first, or 2^64 pieces
    f.push(Field::new(row + 8, 8, &[0, 1, u64::MAX]));
    let at = rows_at + d.below(tracks + 1) * 136;
    f.extend([
        Field::new(at + 12, 4, &[]),
        Field::new(at + 16, 8, len),
        Field::new(at + 24, 8, len),
        Field::new(at + 32, 8, &[]),
        Field::new(at + 40, 8, &[]),
        Field::new(at + 48, 8, &[]),
        Field::new(at + 120, 8, &[]),
        Field::new(at + 128, 4, &[1, 2, 3]),
        Field::new(at + 132, 4, &[]),
    ]);
    f
}

/// Most bytes a later writer's row or fixed part a draw makes holds past this build's.
const ROW_EXTRA_MAX: usize = 16;

/// Row lengths of a later writer drawn from the input, each this build's or up to [ROW_EXTRA_MAX] bytes longer, and
/// the bytes past this build's fields.
fn later_lens(d: &mut Draw<'_>) -> RowLens {
    let w = RowLens::WRITTEN;
    let mut longer = |n: usize| n + d.below(ROW_EXTRA_MAX + 1);
    RowLens {
        dir_at: longer(w.dir_at),
        entry: longer(w.entry),
        list: longer(w.list),
        page: longer(w.page),
        stretch: longer(w.stretch),
        fill: d.u8(),
    }
}

/// The index block `b` with each entry cut to `len` bytes, shorter than [ENTRY_LEN], the head's entry length saying
/// so: refused once resealed.
fn cut_entries(b: &[u8], len: usize) -> Vec<u8> {
    let entries_at = get(b, 32, 4) as usize;
    let n = get(b, 12, 4) as usize;
    let entry = layout(b).entry;
    let Some(entries) = span(b, entries_at, entries_at + n * entry) else {
        return b.to_vec();
    };
    let mut out = b[..entries_at].to_vec();
    for e in entries.chunks(entry) {
        out.extend_from_slice(&e[..len.min(entry)]);
    }
    out.extend_from_slice(&[0; 4]);
    let total = out.len();
    out[8..12].copy_from_slice(&(total as u32).to_le_bytes());
    out[58..60].copy_from_slice(&(len as u16).to_le_bytes());
    out
}

/// A piece head block of tracks drawn from the input, one in four with ended tracks and ranges of ended numbers.
pub(crate) fn piece_head_block(d: &mut Draw<'_>, id: BlockId) -> Vec<u8> {
    let mut tracks: Vec<TrackStart> = (0..d.below(3))
        .map(|t| TrackStart {
            track_id: TrackId::new(t as u64 + 1),
            track_number: TrackNum::new(t as u32 + 1),
            next_item: ItemNum::new(u64::from(d.u16())),
            from_tick: i64::from(d.u16() as i16),
            owner: OwnerId([d.u8(); 32]),
            hash: TrackHash([d.u8(); 32]),
            incomplete: d.bool(),
            not_carried: d.bool(),
            keys_carried: d.bool(),
            ended: false,
        })
        .collect();
    let head = PieceHead {
        ident: ident(d),
        prev: d
            .bool()
            .then(|| (ContentHash([d.u8(); 32]), PieceId([d.u8() | 1; 16]))),
        prev_session: SessionTag::from_u32(d.u32()),
        integrity: ww_tape::Integrity::Full,
        unlisted_keys_unknown: false,
    };
    let mut ranges = Vec::new();
    if d.below(4) == 3 {
        if let Some(t) = tracks.first_mut() {
            t.ended = true;
        }
        let mut from = 4;
        for _ in 0..d.below(4) {
            let last = from + u32::from(d.u8());
            ranges.push(EndedRange {
                first: TrackNum::new(from),
                last: TrackNum::new(last),
            });
            from = last + 2;
        }
    }
    let mut buf = vec![0u8; piece_head_len_with(tracks.len(), ranges.len())];
    let n =
        write_piece_head_with(&mut buf, id, &head, (&tracks, &ranges)).expect("a valid piece head");
    buf.truncate(n);
    buf
}

/// A tail naming a close of `close_len` bytes at `close_offset` in a piece of `piece_len` bytes.
pub(crate) fn tail_block(
    id: BlockId,
    piece_len: u64,
    close_offset: u64,
    close_len: u32,
    hash: ContentHash,
) -> Vec<u8> {
    let tail = Tail {
        piece_len,
        close_offset,
        close_len,
        reason: CloseReason::Closed,
        hash,
        ident: None,
        next: None,
    };
    let mut b = vec![0u8; TAIL_LEN];
    tail.write(&mut b, id);
    b
}

/// The fields of a tail.
pub(crate) const TAIL_FIELDS: [Field<'static>; 5] = [
    Field::new(32, 8, &[TAIL_LEN as u64, u64::MAX - 343]),
    Field::new(40, 8, &[u64::MAX - 343, u64::MAX]),
    Field::new(48, 4, &[u32::MAX as u64, 180]),
    Field::new(52, 1, &[1, 2, 3, 4]),
    Field::new(53, 1, &[1]),
];

/// An index, close, piece head or tail block drawn from the input, whose head, directory, entries, offsets or
/// tracks take hostile values.
pub fn index(data: &[u8]) -> Vec<u8> {
    let mut d = Draw::new(data);
    let id = BlockId::new(SESSION, u64::from(d.u8()));
    match d.u8() % 6 {
        0 => {
            let mut b = close_block(&mut d, id, [Some(0), Some(64)], ContentHash([7; 32]));
            let tracks = get(&b, 12, 4) as usize;
            let removed = get(&b, 188, 4) as usize;
            let len = [b.len() as u64];
            let short = is_short(&b);
            let removed = (removed, removed_row_len(&b));
            let fields = close_fields(&mut d, short, (tracks, removed), &len);
            hit_some(&mut d, &mut b, &fields);
            seal(&mut b);
            b
        }
        1 => {
            let mut b = piece_head_block(&mut d, id);
            let tracks = get(&b, 12, 4) as usize;
            let at = 152 + d.below(tracks + 1) * 96;
            let fields = [
                Field::new(88, 4, &[1, 2]),
                Field::new(92, 4, &[]),
                Field::new(144, 2, &[0, 95, 97, 0xFFFF]),
                // the integrity level: CrcOnly, None, the first unknown
                Field::new(146, 1, &[1, 2, 3]),
                // the count of ranges, in a head of version 3, and the last range
                Field::new(148, 2, &[0, 1, 4096, 4097]),
                Field::new(b.len() - 12, 4, &[0, 1, 2]),
                Field::new(b.len() - 8, 4, &[0, 0xFFFF_FFFF]),
                Field::new(at, 8, &[]),
                Field::new(at + 16, 8, &[u64::MAX]),
                Field::new(at + 24, 8, &[]),
                Field::new(12, 4, &[]),
            ];
            hit_some(&mut d, &mut b, &fields);
            seal(&mut b);
            b
        }
        2 => {
            let mut b = tail_block(id, 2000, 1000, 400, ContentHash([3; 32]));
            hit_some(&mut d, &mut b, &TAIL_FIELDS);
            seal(&mut b);
            b
        }
        k => {
            let kind = if k % 2 == 0 {
                IndexKind::Final
            } else {
                IndexKind::Checkpoint
            };
            // at most 6 entries in a checkpoint, 3 in a final index with a page row each: widened, either stays
            // within the builders' 1.5 KiB
            let n = d.below(if kind == IndexKind::Final { 4 } else { 7 });
            let e = entries(&mut d, n, kind == IndexKind::Final);
            let lens = match d.u8() % 4 {
                0 => later_lens(&mut d),
                _ => RowLens::WRITTEN,
            };
            let mut b = index_block_as(&mut d, id, kind, &e, &lens);
            match d.u8() % 8 {
                0 => {
                    // entries one or a few bytes short of this build's, which a reader refuses
                    b = cut_entries(&b, ENTRY_LEN - 1 - d.below(8));
                    reseal_index(&mut b);
                }
                1 => {
                    // an index of a later kind, which a reader skips
                    put(&mut b, 56, 1, 2 + d.below(254) as u64);
                    reseal_index(&mut b);
                }
                _ => {}
            }
            hit_index(&mut d, &mut b);
            reseal_index(&mut b);
            b
        }
    }
}
