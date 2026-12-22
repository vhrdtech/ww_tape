use super::*;
use crate::ClockNum;
use crate::ItemNum;
use crate::tests::id;
use crate::{BlockWriter, ClockTime, EndMode};

fn entry(track_id: u64, offset: u64) -> IndexEntry {
    IndexEntry {
        offset,
        // blocks of 64 bytes, a writer's own entries spaced at least that far apart
        len: 64,
        kind: BlockKind::Events,
        level: 0,
        tree: 0,
        track_id: TrackId::new(track_id),
        number: track_id as u32 + 1,
        second: 0,
        first_item: ItemNum::new(offset * 10),
        count: 10,
        first_tick: -(offset as i64),
        last_tick: offset as i64,
        latest_end: offset as i64 + 3,
        repeat: offset % 2 == 1,
        relation_break: false,
        grid_start: false,
        unit: crate::piece::UnitHash([offset.to_le_bytes()[0]; 32]),
        unhashed: false,
        // every third entry a chunk with a range relation, (0, 0) and values past i64 among them
        range: match offset % 3 {
            0 => None,
            1 => Some((0, 0)),
            _ => Some((offset, u64::MAX - offset)),
        },
        tile: None,
        key: None,
        deleted: false,
    }
}

fn write(head: &IndexHead, entries: &[IndexEntry]) -> Vec<u8> {
    let mut buf = vec![0u8; index_len(head, entries, &[])];
    let n = write_index(&mut buf, id(5), head, entries, &[], &[]).unwrap();
    assert_eq!(n, buf.len());
    buf
}

/// An index of no entries is shorter than one entry: the entry length is bounded by the format's cap, not the block.
#[test]
fn empty_index_round_trip() {
    for kind in [IndexKind::Checkpoint, IndexKind::Final] {
        let head = IndexHead {
            kind,
            self_offset: 10,
            prev: Some(7),
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        };
        let bytes = write(&head, &[]);
        assert!(bytes.len() < ENTRY_LEN, "{kind:?}: {} bytes", bytes.len());
        let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
        assert_eq!((ix.kind(), ix.entry_count(), ix.prev()), (kind, 0, Some(7)));
    }
}

#[test]
fn checkpoint_round_trip() {
    let entries: Vec<_> = (0..5).map(|i| entry(i % 2, 1000 + i * 300)).collect();
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 2500,
        prev: Some(400),
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, &entries);
    let block = Block::read(&bytes).unwrap();
    assert_eq!(
        (block.kind, block.seq, block.record_count),
        (BlockKind::Index, 5, 5)
    );
    let ix = IndexBlock::read(&block).unwrap();
    assert_eq!(ix.kind(), IndexKind::Checkpoint);
    assert_eq!((ix.self_offset(), ix.prev()), (2500, Some(400)));
    assert_eq!(ix.entries().collect::<Vec<_>>(), entries);
    assert_eq!(ix.lists().count(), 0);
    assert_eq!(
        bytes.len(),
        32 + 40 + 5 * ENTRY_LEN + 4,
        "a checkpoint has no pages"
    );
    let first = IndexHead { prev: None, ..head };
    let ix_bytes = write(&first, &entries);
    assert_eq!(
        IndexBlock::read(&Block::read(&ix_bytes).unwrap())
            .unwrap()
            .prev(),
        None
    );
}

/// A reader of one track reads the head and that track's entries alone, each checked by its CRC.
#[test]
fn final_index_reads_one_track_from_its_head() {
    let mut entries: Vec<_> = (0..40)
        .map(|i| entry([0, 3, 7, 9][i as usize % 4], i * 64))
        .collect();
    entries.sort_by_key(|e| (e.track_id, e.offset));
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 9000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, &entries);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(
        ix.lists().map(|t| t.track_id.get()).collect::<Vec<_>>(),
        [0, 3, 7, 9]
    );

    let head_len = IndexBlock::head_len(&bytes[..HEAD_LEN_PREFIX]).unwrap();
    assert_eq!(
        head_len,
        32 + 40 + 4 * LIST_LEN,
        "the rows aren't in the head"
    );
    let only_head = IndexBlock::read_head(&bytes[..head_len]).unwrap();
    assert_eq!(only_head.entries().count(), 0, "entries aren't in the head");
    let list = only_head.track_lists(TrackId::new(7)).next().unwrap();
    assert_eq!((list.first, list.count), (20, 10));
    let (from, n) = only_head.list_range(&list);
    let got: Vec<_> = only_head
        .list_entries(&list, &bytes[from..from + n])
        .unwrap()
        .collect();
    assert_eq!(got, entries[20..30]);
    assert!(only_head.track_lists(TrackId::new(4)).next().is_none());

    let mut bad = bytes[from..from + n].to_vec();
    bad[3] ^= 1;
    assert!(matches!(
        only_head.list_entries(&list, &bad),
        Err(IndexError::BadEntries)
    ));
    let mut head_bad = bytes[..head_len].to_vec();
    head_bad[60] ^= 1;
    assert_eq!(
        IndexBlock::read_head(&head_bad).unwrap_err(),
        IndexError::BadHeadCrc
    );
}

#[test]
fn final_index_must_be_sorted() {
    let entries = [entry(3, 0), entry(1, 64)];
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 0,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let mut buf = vec![0u8; 4096];
    assert!(matches!(
        write_index(&mut buf, id(0), &head, &entries, &[], &[]),
        Err(IndexError::Invalid(_))
    ));
    let short = &mut [0u8; 40][..];
    assert!(matches!(
        write_index(short, id(0), &head, &[], &[], &[]),
        Err(IndexError::Full { .. })
    ));
}

/// A final index whose track lists overlapping blocks is refused when written, as every reader refuses it.
#[test]
fn final_index_refuses_overlapping_blocks() {
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 0,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let mut buf = vec![0u8; 4096];
    // a block of 100 bytes at 0 and one at 64 of the same track overlap
    let overlap = [
        IndexEntry {
            len: 100,
            ..entry(1, 0)
        },
        entry(1, 64),
    ];
    assert_eq!(
        write_index(&mut buf, id(0), &head, &overlap, &[], &[]),
        Err(IndexError::Invalid("a track's blocks overlap"))
    );
    // so do blocks of two lists of a track, also where the later list has the earlier block
    let level = |level, offset, len| IndexEntry {
        len,
        kind: BlockKind::Series,
        level,
        ..entry(1, offset)
    };
    for lists in [
        [level(0, 0, 100), level(1, 64, 64)],
        [level(0, 64, 64), level(1, 0, 100)],
        [level(0, 64, 64), level(1, 64, 64)],
    ] {
        assert_eq!(
            write_index(&mut buf, id(0), &head, &lists, &[], &[]),
            Err(IndexError::Invalid("a track's blocks overlap"))
        );
    }
    // blocks of different tracks are listed apart, each track in file order
    let n = write_index(
        &mut buf,
        id(0),
        &head,
        &[entry(1, 0), entry(2, 64)],
        &[],
        &[],
    )
    .unwrap();
    let ix = IndexBlock::read(&Block::read(&buf[..n]).unwrap()).unwrap();
    for t in ix.lists() {
        let (from, len) = ix.list_range(&t);
        assert!(ix.list_entries(&t, &buf[from..from + len]).is_ok());
    }
}

#[test]
fn entries_of_blocks() {
    let mut buf = [0u8; 128];
    let mut w = BlockWriter::new(&mut buf, BlockKind::Records, id(3), &[ClockNum::new(1)]).unwrap();
    w.push(
        TrackNum::new(2),
        ClockTime::new(ClockNum::new(1), 5),
        &[b"x"],
    )
    .unwrap();
    w.push(
        TrackNum::new(4),
        ClockTime::new(ClockNum::new(1), 6),
        &[b"y"],
    )
    .unwrap();
    let len = w.finish();
    let e = IndexEntry::of_block(77, &Block::read(&buf[..len]).unwrap()).unwrap();
    assert_eq!(
        (e.offset, e.len, e.kind, e.track_id, e.count),
        (77, len as u32, BlockKind::Records, RECORDS_TRACK_ID, 2)
    );

    let head = crate::ChunkHead {
        kind: BlockKind::Events,
        track_id: TrackId::new(0xfeed),
        track_number: TrackNum::new(2),
        first_item: ItemNum::new(4096),
        count: 3,
        first_tick: 10,
        last_tick: 30,
        latest_end: 45,
        time_mode: 0,
        end_mode: EndMode::Durations,
        grid: None,
        tile: crate::TileCoords::NONE,
        level: 0,
    };
    let col = [0u8; 24];
    let cols = [(
        crate::ColumnSpec {
            kind: crate::ColumnKind::Starts,
            codec: crate::Codec::RAW,
            param: 0,
            len: 24,
        },
        &col[..],
    )];
    let mut cb = vec![0u8; crate::chunk::chunk_len(&head, &[cols[0].0], 0)];
    let n = crate::chunk::write_chunk(&mut cb, id(1), &head, &cols, 0).unwrap();
    let e = IndexEntry::of_block(4000, &Block::read(&cb[..n]).unwrap()).unwrap();
    assert_eq!(Some(e), IndexEntry::of_chunk(4000, n, &head));
    assert_eq!(
        (
            e.track_id.get(),
            e.first_item.get(),
            e.count,
            e.first_tick,
            e.last_tick,
            e.latest_end
        ),
        (0xfeed, 4096, 3, 10, 30, 45)
    );

    // a summary block: the fields of its head, its nodes left zero
    use crate::summary::{EventFields, Layout, SummaryHead, SummaryWriter, Tree, summary_len};
    let h = SummaryHead {
        track_id: TrackId::new(0xabc),
        track_number: TrackNum::new(5),
        tree: Tree::Events,
        level: 0,
        node_shift: 11,
        layout: Layout::Events(EventFields {
            flags: false,
            latest_end: true,
        }),
        first_item: ItemNum::new(512),
        items: 3000,
        first_tick: -7,
        last_tick: 29_983,
        latest_end: 29_995,
        tile: crate::TileCoords::NONE,
    };
    let mut sb = vec![0u8; summary_len(&h).unwrap()];
    let n = SummaryWriter::new(&mut sb, id(3), &h).unwrap().finish();
    assert_eq!(n, sb.len());
    let block = Block::read(&sb).unwrap();
    assert_eq!(block.summary_head(), Some(h));
    let e = IndexEntry::of_block(10, &block).unwrap();
    assert_eq!(
        (e.kind, e.len as usize, e.track_id.get(), e.track()),
        (BlockKind::Summary, sb.len(), 0xabc, Some(TrackNum::new(5)))
    );
    assert_eq!((e.tree, e.level), (1, h.level));
    assert_eq!((e.first_item, e.count), (h.first_item, h.items));
    assert_eq!(e.first_item, ItemNum::new(512));
    assert_eq!(e.first_tick, -7);
    assert_eq!(
        (e.first_tick, e.last_tick, e.latest_end),
        (h.first_tick, h.last_tick, h.latest_end)
    );

    let ix = write(
        &IndexHead {
            kind: IndexKind::Checkpoint,
            self_offset: 0,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        },
        &[],
    );
    assert!(
        IndexEntry::of_block(0, &Block::read(&ix).unwrap()).is_none(),
        "an index lists no index"
    );
}

#[test]
fn damaged_heads_are_refused() {
    let entries: Vec<_> = (0..3).map(|i| entry(1, i * 100)).collect();
    let bytes = write(
        &IndexHead {
            kind: IndexKind::Final,
            self_offset: 0,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        },
        &entries,
    );
    for at in 24..bytes.len() - 4 {
        let mut b = bytes.clone();
        b[at] ^= 0x10;
        // the block CRC is rewritten: only the head CRC and the ranges stand between the damage and the reader
        seal(&mut b);
        if let Ok(block) = Block::read(&b) {
            let r = IndexBlock::read(&block);
            if at < 32 + 24 + 24 {
                assert!(r.is_err(), "head byte {at}");
            }
        }
    }
}

/// Renumbering an index block rewrites its head CRC too, so its head still reads.
#[test]
fn renumbered_index_block_reads() {
    let entries: Vec<_> = (0..3).map(|i| entry(i, 100 * i)).collect();
    for kind in [IndexKind::Checkpoint, IndexKind::Final] {
        let head = IndexHead {
            kind,
            self_offset: 900,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        };
        let mut bytes = write(&head, &entries);
        crate::set_id(&mut bytes, id(77)).unwrap();
        let block = Block::read(&bytes).unwrap();
        assert_eq!(block.seq, 77);
        assert_eq!(IndexBlock::read(&block).unwrap().entry_count(), 3);
        let head_len = IndexBlock::head_len(&bytes).unwrap();
        assert!(IndexBlock::read_head(&bytes[..head_len]).is_ok());
    }
}

/// Index, close, tail and piece head blocks are the writer's own: not taken as deferred blocks.
#[test]
fn structural_blocks_are_not_deferred() {
    let mut w = crate::TapeWriter::create_on(crate::MemSink::new(), crate::SyncPolicy::None);
    let mut defs = crate::Definitions::new();
    crate::tests::hold(
        &mut defs,
        &crate::tests::test_definitions(ClockNum::new(1), &[1]),
    )
    .unwrap();
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 0,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let index = write(&head, &[entry(1, 0)]);
    assert!(matches!(
        w.defer_block(&defs, index),
        Err(crate::WriteError::Index(IndexError::Invalid(_)))
    ));
    let mut tail = [0u8; crate::piece::TAIL_LEN];
    crate::piece::Tail {
        piece_len: 1000,
        close_offset: 0,
        close_len: 200,
        reason: crate::CloseReason::Closed,
        hash: crate::piece::ContentHash([0; 32]),
        ident: None,
        next: None,
    }
    .write(&mut tail, id(0));
    assert!(w.defer_block(&defs, tail.to_vec()).is_err());
    let mut buf = [0u8; 64];
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id(0), &[ClockNum::new(1)]).unwrap();
    b.push(
        TrackNum::new(1),
        ClockTime::new(ClockNum::new(1), 5),
        &[b"x"],
    )
    .unwrap();
    let len = b.finish();
    w.defer_block(&defs, buf[..len].to_vec()).unwrap();
    w.close().unwrap();
}

/// An entry naming no block (length 0, longer than a block, an end past u64) is refused when a whole block or a
/// track's entries are read, and by the writer.
#[test]
fn entries_naming_no_block_are_refused() {
    let entries: Vec<_> = (0..3).map(|i| entry(1, i * 400)).collect();
    let bad_entries = [
        IndexEntry {
            len: 0,
            ..entries[1]
        },
        IndexEntry {
            len: (crate::MAX_BLOCK_LEN + 1) as u32,
            ..entries[1]
        },
        IndexEntry {
            offset: u64::MAX - 10,
            ..entries[1]
        },
    ];
    for kind in [IndexKind::Checkpoint, IndexKind::Final] {
        let head = IndexHead {
            kind,
            self_offset: 9000,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        };
        let bytes = write(&head, &entries);
        let at = IndexBlock::read(&Block::read(&bytes).unwrap())
            .unwrap()
            .entry_offset(1)
            .unwrap();
        for bad in bad_entries {
            let mut buf = vec![0u8; bytes.len()];
            assert!(matches!(
                write_index(
                    &mut buf,
                    id(5),
                    &head,
                    &[entries[0], bad, entries[2]],
                    &[],
                    &[]
                ),
                Err(IndexError::Invalid(_))
            ));
            // the bad entry patched in, every CRC over it made good again
            let mut b = bytes.clone();
            b[at..at + ENTRY_LEN].copy_from_slice(&bad.encode());
            if kind == IndexKind::Final {
                let entries_at = IndexBlock::head_len(&b).unwrap();
                let crc = CRC.checksum(&b[entries_at..b.len() - CRC_LEN]);
                b[DIR_AT + 24..DIR_AT + 28].copy_from_slice(&crc.to_le_bytes());
                restamp_head(&mut b);
            }
            seal(&mut b);
            let block = Block::read(&b).unwrap();
            assert_eq!(
                IndexBlock::read(&block).unwrap_err(),
                IndexError::BadEntries,
                "{kind:?} {bad:?}"
            );
            if kind == IndexKind::Final {
                let only_head = IndexBlock::read_head(&b).unwrap();
                let list = only_head.track_lists(TrackId::new(1)).next().unwrap();
                let (from, n) = only_head.list_range(&list);
                assert!(matches!(
                    only_head.list_entries(&list, &b[from..from + n]),
                    Err(IndexError::BadEntries)
                ));
            }
        }
    }
}

/// Entries and offsets past the last are None, never an overflow.
#[test]
fn entry_past_the_last_is_none() {
    let entries: Vec<_> = (0..3).map(|i| entry(1, i * 400)).collect();
    let bytes = write(
        &IndexHead {
            kind: IndexKind::Checkpoint,
            self_offset: 9000,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        },
        &entries,
    );
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entry_offset(3), Some(bytes.len() - CRC_LEN));
    assert_eq!(ix.entry_offset(4), None);
    assert_eq!(ix.entry(usize::MAX), None);
    assert_eq!(ix.entry_offset(usize::MAX), None);
}

/// A directory list over more entries than the block holds is refused by the head, and a list not of this block
/// by [IndexBlock::track_entries].
#[test]
fn lists_past_the_entries_are_refused() {
    let entries: Vec<_> = (0..4).map(|i| entry(i % 2, i * 400)).collect();
    let mut sorted = entries.clone();
    sorted.sort_by_key(|e| (e.track_id, e.offset));
    let bytes = write(
        &IndexHead {
            kind: IndexKind::Final,
            self_offset: 9000,
            prev: None,
            page_entries: DEFAULT_PAGE_ENTRIES.get(),
        },
        &sorted,
    );
    let mut b = bytes.clone();
    // the second list's count: u32::MAX
    b[DIR_AT + LIST_LEN + 20..DIR_AT + LIST_LEN + 24].copy_from_slice(&u32::MAX.to_le_bytes());
    restamp_head(&mut b);
    seal(&mut b);
    assert!(matches!(
        IndexBlock::read_head(&b),
        Err(IndexError::Bound(_))
    ));
    let ix = IndexBlock::read_head(&bytes).unwrap();
    let list = TrackList {
        first: 3,
        count: 2,
        ..ix.track_lists(TrackId::new(1)).next().unwrap()
    };
    let (from, n) = ix.list_range(&list);
    assert_eq!(from + n, bytes.len() - CRC_LEN + ENTRY_LEN);
    assert!(matches!(
        ix.list_entries(&list, &[]),
        Err(IndexError::BadEntries)
    ));
}

/// An index whose entry is marked unhashed (flag bit 2, reserved) is refused as a level this build doesn't handle.
/// An entry of a writer below Integrity::Full is marked unhashed and holds no unit hash: it reads back so.
#[test]
fn an_unhashed_entry_reads_back_with_no_unit_hash() {
    let entries: Vec<_> = (0..3)
        .map(|i| IndexEntry {
            unit: crate::piece::UnitHash::NONE,
            unhashed: true,
            ..entry(i % 2, 1000 + i * 300)
        })
        .collect();
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 2500,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, &entries);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    let at = ix.entry_offset(1).unwrap() + 15;
    assert_eq!(bytes[at] & ENTRY_UNHASHED, ENTRY_UNHASHED, "marked");
    assert_eq!(ix.entries().collect::<Vec<_>>(), entries);
}

/// An entry with its flag byte or range rewritten in a final index, its list, head and block CRCs made good again:
/// refused alike by a whole read and by one track's entries read alone.
fn refused_both_ways(change: impl Fn(&mut [u8]), error: IndexError) {
    let entries: Vec<_> = (0..4).map(|i| entry(i / 2, 1000 + i * 300)).collect();
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 4000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let mut bytes = write(&head, &entries);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    let list = ix.track_lists(TrackId::new(1)).next().unwrap();
    let (from, n) = ix.list_range(&list);
    let (row_at, _) = ix.rows_range(&list);
    change(&mut bytes[from..from + ENTRY_LEN]);
    // the list's CRC in the directory, its page's row and the rows' CRC, then the head CRC and the block CRC
    let dir_at = DIR_AT + LIST_LEN + 24;
    let crc = crate::CRC.checksum(&bytes[from..from + n]);
    bytes[dir_at..dir_at + 4].copy_from_slice(&crc.to_le_bytes());
    let row = PageRow::of_entries(&bytes[from..from + n], ENTRY_LEN).encode();
    bytes[row_at..row_at + PAGE_LEN].copy_from_slice(&row);
    let rows_crc = crate::CRC.checksum(&row);
    bytes[dir_at + 8..dir_at + 12].copy_from_slice(&rows_crc.to_le_bytes());
    restamp_head(&mut bytes);
    seal(&mut bytes);
    let block = Block::read(&bytes).expect("a good block");
    assert_eq!(IndexBlock::read(&block).err(), Some(error));
    let ix = IndexBlock::read_head(&bytes).unwrap();
    let list = ix.track_lists(TrackId::new(1)).next().unwrap();
    assert_eq!(
        ix.list_entries(&list, &bytes[from..from + n]).err(),
        Some(error)
    );
}

/// One check of an entry on every read: an unhashed entry holding a unit hash, unknown flag bits, a range that decreases or sits on a block
/// that isn't a chunk, a relation break or grid start on a block that is neither an events chunk nor a series chunk of level
/// 0, refused by a whole index and by one track's entries alike.
#[test]
fn an_entry_is_checked_the_same_on_every_read() {
    refused_both_ways(|e| e[15] |= ENTRY_UNHASHED, IndexError::BadEntries);
    refused_both_ways(
        |e| e[15] |= 1 << 7,
        IndexError::Invalid("an entry flag this build doesn't know"),
    );
    // a key or a deletion on a chunk's entry
    refused_both_ways(|e| e[15] |= ENTRY_KEYED, IndexError::BadEntries);
    refused_both_ways(|e| e[15] |= ENTRY_DELETED, IndexError::BadEntries);
    refused_both_ways(
        |e| {
            e[15] |= ENTRY_RANGE;
            e[ENTRY_RANGE_AT..ENTRY_RANGE_AT + 8].copy_from_slice(&5u64.to_le_bytes());
            e[ENTRY_RANGE_AT + 8..ENTRY_RANGE_AT + 16].copy_from_slice(&4u64.to_le_bytes());
        },
        IndexError::BadEntries,
    );
    refused_both_ways(
        |e| {
            e[15] |= ENTRY_RANGE;
            e[12] = BlockKind::Summary.to_u8();
        },
        IndexError::BadEntries,
    );
    refused_both_ways(
        |e| {
            e[15] |= ENTRY_BREAK;
            e[12] = BlockKind::Series.to_u8();
            e[13] = 1;
        },
        IndexError::BadEntries,
    );
    refused_both_ways(
        |e| {
            e[15] |= ENTRY_BREAK;
            e[12] = BlockKind::Summary.to_u8();
        },
        IndexError::BadEntries,
    );
    // a tile number on an events chunk, and beside a range on a series chunk
    refused_both_ways(|e| e[15] = ENTRY_TILE, IndexError::BadEntries);
    refused_both_ways(
        |e| {
            e[15] = ENTRY_TILE | ENTRY_RANGE;
            e[12] = BlockKind::Series.to_u8();
        },
        IndexError::BadEntries,
    );
}

/// A tile number on the entry of a tile's series summary block (kind 17) reads back; on an event tree's summary block
/// or on a summary block of no tile (kind 6) it is refused.
#[test]
fn summary_entries_carry_tile_numbers() {
    let tree = |t: crate::summary::Tree| IndexEntry {
        kind: BlockKind::TileSummary,
        tree: t.to_u8(),
        range: None,
        tile: Some(7 << 12 | 3 << 6 | 2 << 3 | 5),
        key: None,
        deleted: false,
        ..entry(1, 1000)
    };
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 4000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let series = [tree(crate::summary::Tree::Series)];
    let bytes = write(&head, &series);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entries().collect::<Vec<_>>(), series);
    refused_both_ways(
        |e| {
            e[15] = ENTRY_TILE;
            e[12] = BlockKind::TileSummary.to_u8();
            e[14] = crate::summary::Tree::Events.to_u8();
        },
        IndexError::BadEntries,
    );
    refused_both_ways(
        |e| {
            e[15] = ENTRY_TILE;
            e[12] = BlockKind::Summary.to_u8();
            e[14] = crate::summary::Tree::Series.to_u8();
        },
        IndexError::BadEntries,
    );
}

/// Grid chunks' tile numbers, 0 and all 128 bits among them, read back from bytes 72..88 under flag bit 4; a series
/// chunk's entry without one keeps those bytes zero.
#[test]
fn tile_numbers_round_trip() {
    let tiles = [
        None,
        Some(0),
        Some(1),
        Some(7 << 12 | 3 << 6 | 2 << 3 | 5),
        Some(u128::MAX),
    ];
    let entries: Vec<_> = tiles
        .iter()
        .enumerate()
        .map(|(i, tile)| IndexEntry {
            kind: BlockKind::Series,
            range: None,
            tile: *tile,
            key: None,
            deleted: false,
            ..entry(1, 1000 + i as u64 * 300)
        })
        .collect();
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 4000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, &entries);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entries().collect::<Vec<_>>(), entries);
    let at = DIR_AT;
    let first = &bytes[at..at + ENTRY_LEN];
    assert_eq!(first[ENTRY_FLAGS_AT] & ENTRY_TILE, 0);
    assert_eq!(first[ENTRY_RANGE_AT..ENTRY_UNIT_AT], [0; 16]);
    let last = &bytes[at + 4 * ENTRY_LEN..at + 5 * ENTRY_LEN];
    assert_eq!(last[ENTRY_FLAGS_AT] & ENTRY_TILE, ENTRY_TILE);
    assert_eq!(last[ENTRY_RANGE_AT..ENTRY_UNIT_AT], [0xff; 16]);
}

/// A series chunk's grid start reads back from flag bit 3, the bit an events chunk's relation break takes; with a
/// tile number beside it; an events chunk's bit 3 reads as its relation break, not a grid start.
#[test]
fn grid_starts_round_trip() {
    let entries: Vec<_> = [(BlockKind::Series, None), (BlockKind::Series, Some(9))]
        .into_iter()
        .enumerate()
        .map(|(i, (kind, tile))| IndexEntry {
            kind,
            range: None,
            tile,
            grid_start: true,
            ..entry(1, 1000 + i as u64 * 300)
        })
        .chain([IndexEntry {
            relation_break: true,
            ..entry(1, 2000)
        }])
        .collect();
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 4000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, &entries);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entries().collect::<Vec<_>>(), entries);
    let at = DIR_AT;
    for k in 0..3 {
        assert_eq!(
            bytes[at + k * ENTRY_LEN + ENTRY_FLAGS_AT] & ENTRY_BREAK,
            ENTRY_BREAK
        );
    }
}

/// A checkpoint whose entries are `len` bytes, each the first `len` bytes of a written one, its head saying so and
/// its CRCs made good.
fn entries_cut_to(entries: &[IndexEntry], len: usize) -> Vec<u8> {
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 4000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    let bytes = write(&head, entries);
    let at = DIR_AT;
    let mut out = bytes[..at].to_vec();
    for e in bytes[at..bytes.len() - CRC_LEN].chunks(ENTRY_LEN) {
        out.extend_from_slice(&e[..len]);
    }
    out.extend([0; CRC_LEN]);
    let n = out.len() as u32;
    out[8..12].copy_from_slice(&n.to_le_bytes());
    out[58..60].copy_from_slice(&(len as u16).to_le_bytes());
    restamp_head(&mut out);
    seal(&mut out);
    out
}

/// An entry shorter than [ENTRY_LEN], the fewest bytes this build reads, is refused by its head.
#[test]
fn entries_shorter_than_this_build_reads_are_refused() {
    let entries: Vec<_> = (0..4).map(|i| entry(i / 2, 1000 + i * 300)).collect();
    let short = entries_cut_to(&entries, ENTRY_LEN - 1);
    assert_eq!(
        IndexBlock::read(&Block::read(&short).unwrap()).err(),
        Some(IndexError::BadHead)
    );
}

/// A series chunk's entry carries its overview level, at most GRID_OVERVIEW_LEVELS_MAX, beside a tile number or,
/// made by a scan, without one; an events chunk's carries none. A writer refuses the others and a reader takes them
/// for bad entries.
#[test]
fn overview_levels_of_entries_are_checked() {
    let series = IndexEntry {
        kind: BlockKind::Series,
        range: None,
        tile: Some(5),
        key: None,
        deleted: false,
        level: 2,
        ..entry(1, 400)
    };
    let top = IndexEntry {
        level: GRID_OVERVIEW_LEVELS_MAX,
        ..series
    };
    let scanned = IndexEntry {
        tile: None,
        key: None,
        deleted: false,
        ..series
    };
    for e in [series, top, scanned] {
        assert!(e.is_valid(), "{e:?}");
        assert_eq!(IndexEntry::read(&e.encode()), Ok(e), "reads back");
    }
    let bad = [
        IndexEntry {
            level: GRID_OVERVIEW_LEVELS_MAX + 1,
            ..series
        },
        IndexEntry {
            level: 1,
            range: None,
            ..entry(1, 400)
        },
    ];
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 9000,
        prev: None,
        page_entries: DEFAULT_PAGE_ENTRIES.get(),
    };
    for e in bad {
        assert!(!e.is_valid(), "{e:?}");
        let mut buf = vec![0u8; index_len(&head, &[e], &[])];
        assert!(
            matches!(
                write_index(&mut buf, id(5), &head, &[e], &[], &[]),
                Err(IndexError::Invalid(_))
            ),
            "{e:?}"
        );
        assert_eq!(IndexEntry::read(&e.encode()), Err(IndexError::BadEntries));
    }
}

/// A key on a state record's entry holds only where the entry is marked repeated: a keyed record is a state record.
#[test]
fn a_keyed_entry_without_its_repeat_mark_is_refused() {
    let key = KeyId::of(b"/a/b").expect("a short key");
    let mut e = IndexEntry {
        kind: BlockKind::KeyedPuts,
        track_id: STATE_TRACK_ID,
        second: key.len,
        repeat: true,
        range: None,
        key: Some(key),
        // a state record's time in all three tick fields
        first_tick: 7,
        last_tick: 7,
        latest_end: 7,
        ..entry(1, 4)
    };
    assert!(e.is_valid(), "a keyed state entry");
    e.repeat = false;
    assert!(!e.is_valid(), "a keyed entry not marked repeated");
}

/// A state record's entry holds its time in all three tick fields: one holding anything else there, as an entry of
/// the earlier layout held its item hash, is refused.
#[test]
fn a_state_entry_with_its_tick_fields_apart_is_refused() {
    let mut e = IndexEntry {
        kind: BlockKind::Records,
        track_id: STATE_TRACK_ID,
        number: 3,
        repeat: true,
        range: None,
        first_tick: 7,
        last_tick: 7,
        latest_end: 7,
        ..entry(1, 4)
    };
    assert!(e.is_valid(), "a state entry");
    assert_eq!(ListKey::of(&e).state_track, 3, "the list of state track 3");
    for (first, last, end) in [(6, 7, 7), (7, 8, 7), (7, 7, 8)] {
        e.first_tick = first;
        e.last_tick = last;
        e.latest_end = end;
        assert!(!e.is_valid(), "ticks {first} {last} {end}");
    }
}

/// An entry's key bit and its kind agree: a key only on an entry of keyed puts, and every entry of keyed puts keyed.
#[test]
fn a_key_and_the_kind_of_keyed_puts_go_together() {
    let key = KeyId::of(b"/a/b").expect("a short key");
    let keyed = IndexEntry {
        kind: BlockKind::KeyedPuts,
        track_id: STATE_TRACK_ID,
        second: key.len,
        repeat: true,
        range: None,
        key: Some(key),
        // a state record's time in all three tick fields
        first_tick: 7,
        last_tick: 7,
        latest_end: 7,
        ..entry(1, 4)
    };
    assert!(keyed.is_valid(), "a keyed state entry");
    let plain_kind = IndexEntry {
        kind: BlockKind::Records,
        ..keyed
    };
    assert!(
        !plain_kind.is_valid(),
        "a key on an entry of a records block"
    );
    let no_key = IndexEntry {
        key: None,
        second: 0,
        ..keyed
    };
    assert!(!no_key.is_valid(), "an entry of keyed puts without a key");
}

/// A final index of pages of 3 entries: one track of 10 entries out of item order, written by offset.
fn paged() -> (Vec<IndexEntry>, Vec<u8>) {
    let mut entries: Vec<_> = (0..10u64)
        .map(|i| IndexEntry {
            // items run backwards over the file: the pages, not the order, say where an item is
            first_item: ItemNum::new((9 - i) * 100),
            ..entry(4, i * 64)
        })
        .collect();
    entries.insert(0, entry(1, 2000));
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 9000,
        prev: None,
        page_entries: 3,
    };
    let bytes = write(&head, &entries);
    (entries, bytes)
}

/// A track's page rows read alone after the head, checked by their CRC.
#[test]
fn rows_read_alone_after_the_head() {
    let (_, bytes) = paged();
    let head_len = IndexBlock::head_len(&bytes[..HEAD_LEN_PREFIX]).unwrap();
    assert_eq!(head_len, DIR_AT + 2 * LIST_LEN, "two lists");
    let only_dir = IndexBlock::read_head(&bytes[..head_len]).unwrap();
    let list = only_dir.track_lists(TrackId::new(4)).next().unwrap();
    assert_eq!((list.first_page, only_dir.page_count(&list)), (1, 4));
    assert_eq!(only_dir.pages(&list).count(), 0, "no row is in the head");
    // the track's rows alone, after the other list's one, checked by their CRC
    let (rows_at, rows_len) = only_dir.rows_range(&list);
    assert_eq!((rows_at, rows_len), (head_len + PAGE_LEN, 4 * PAGE_LEN));
    let rows: Vec<_> = only_dir
        .page_rows(&list, &bytes[rows_at..rows_at + rows_len])
        .unwrap()
        .collect();
    let mut bad_rows = bytes[rows_at..rows_at + rows_len].to_vec();
    bad_rows[PAGE_LEN + 8] ^= 1;
    assert!(only_dir.page_rows(&list, &bad_rows).is_err(), "a bad row");
    assert!(
        only_dir
            .page_rows(&list, &bytes[rows_at..rows_at + PAGE_LEN])
            .is_err(),
        "a row short"
    );
    let head = IndexBlock::read_head(&bytes[..rows_at + rows_len]).unwrap();
    assert_eq!(head.pages(&list).collect::<Vec<_>>(), rows);
}

/// Each page row holds its entries' CRC and bounds, and a page reads alone, checked by its row.
#[test]
fn a_page_reads_alone_from_the_head() {
    let (entries, bytes) = paged();
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entries_per_page(), 3);
    let head = IndexBlock::read_head(&bytes).unwrap();
    let list = head.track_lists(TrackId::new(4)).next().unwrap();
    let rows: Vec<_> = head.pages(&list).collect();
    let track = &entries[1..];
    for (k, row) in rows.iter().enumerate() {
        let (at, n, count) = head.page_range(&list, k).unwrap();
        assert_eq!(count, if k == 3 { 1 } else { 3 }, "page {k}");
        let got: Vec<_> = head
            .page_entries(&list, k, &bytes[at..at + n])
            .unwrap()
            .collect();
        let want = &track[k * 3..k * 3 + count];
        assert_eq!(got, want, "page {k}");
        assert_eq!(row.crc, crate::CRC.checksum(&bytes[at..at + n]));
        assert_eq!(
            row.first_item,
            want.iter().map(|e| e.first_item).min().unwrap()
        );
        assert_eq!(
            row.end_item,
            want.iter().map(IndexEntry::end_item).max().unwrap()
        );
        assert_eq!(
            row.first_tick,
            want.iter().map(|e| e.first_tick).min().unwrap()
        );
        assert_eq!(
            row.last_tick,
            want.iter().map(|e| e.last_tick).max().unwrap()
        );
        assert_eq!(
            row.latest_end,
            want.iter().map(|e| e.latest_end).max().unwrap()
        );
        let ranges: Vec<_> = want.iter().filter_map(|e| e.range).collect();
        let range = (!ranges.is_empty()).then(|| {
            (
                ranges.iter().map(|r| r.0).min().unwrap(),
                ranges.iter().map(|r| r.1).max().unwrap(),
            )
        });
        assert_eq!(row.range, range, "page {k}");
    }
    assert!(head.page_range(&list, 4).is_none(), "past the last page");
    // item 105 is in the entry of items 100..110, the ninth by offset: the third page holds it
    let holding: Vec<_> = (0..rows.len())
        .filter(|k| rows[*k].holds_items(ItemNum::new(105), ItemNum::new(106)))
        .collect();
    assert_eq!(holding, [2]);
    // a bit flipped in a page: that page is refused, the others read
    let (at, n, _) = head.page_range(&list, 1).unwrap();
    let mut bad = bytes[at..at + n].to_vec();
    bad[40] ^= 1;
    assert_eq!(
        head.page_entries(&list, 1, &bad).err(),
        Some(IndexError::BadEntries)
    );
    assert_eq!(
        head.page_entries(&list, 0, &bad).err(),
        Some(IndexError::BadEntries),
        "another page's bytes"
    );
    let (at0, n0, _) = head.page_range(&list, 0).unwrap();
    assert!(head.page_entries(&list, 0, &bytes[at0..at0 + n0]).is_ok());
}

/// A page row that doesn't match its entries is refused by its rows' CRC; with that CRC and the head and block CRCs
/// made good again, by a whole read and that page's read alike. One track's read reads no row.
#[test]
fn a_forged_page_row_is_refused_every_way() {
    let (_, good) = paged();
    let head = IndexBlock::read_head(&good).unwrap();
    let list = head.track_lists(TrackId::new(4)).next().unwrap();
    let (row_at, rows_len) = head.rows_range(&list);
    let rows_crc_at = DIR_AT + LIST_LEN + 32;
    // each field of the row: CRC, flags, items, ticks, latest end, range
    for field in [0usize, 4, 8, 16, 24, 32, 40, 48, 56] {
        let mut bytes = good.clone();
        bytes[row_at + field] ^= 1;
        seal(&mut bytes);
        let block = Block::read(&bytes).expect("a good block");
        assert_eq!(
            IndexBlock::read(&block).err(),
            Some(IndexError::BadEntries),
            "rows CRC, field {field}"
        );
        let rows = &bytes[row_at..row_at + rows_len];
        assert!(head.page_rows(&list, rows).is_err(), "field {field}");
        let rows_crc = crate::CRC.checksum(rows);
        bytes[rows_crc_at..rows_crc_at + 4].copy_from_slice(&rows_crc.to_le_bytes());
        restamp_head(&mut bytes);
        seal(&mut bytes);
        let block = Block::read(&bytes).expect("a good block");
        assert_eq!(
            IndexBlock::read(&block).err(),
            Some(IndexError::BadEntries),
            "field {field}"
        );
        let ix = IndexBlock::read_head(&bytes).unwrap();
        let (from, n) = ix.list_range(&list);
        assert!(
            ix.list_entries(&list, &bytes[from..from + n]).is_ok(),
            "field {field}"
        );
        let (at, n, _) = ix.page_range(&list, 0).unwrap();
        assert!(
            ix.page_entries(&list, 0, &bytes[at..at + n]).is_err(),
            "field {field}"
        );
    }
}

/// The entries per page are a final index's own, 1 to the cap, and a checkpoint's are 0: a head that says otherwise,
/// or whose lists' first pages don't run back to back, is refused.
#[test]
fn pages_of_a_head_are_checked() {
    let (_, good) = paged();
    let head_len = IndexBlock::head_len(&good).unwrap();
    let forged = |at: usize, v: u32| {
        let mut bytes = good[..head_len].to_vec();
        bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
        restamp_head(&mut bytes);
        IndexBlock::read_head(&bytes).err()
    };
    assert!(forged(60, 0).is_some(), "a final index of no pages");
    assert!(
        forged(60, INDEX_PAGE_ENTRIES_MAX + 1).is_some(),
        "over the cap"
    );
    assert!(forged(60, 2).is_some(), "another page count than the rows");
    assert!(forged(60, 4).is_some(), "another page count than the rows");
    assert!(
        forged(DIR_AT + LIST_LEN + 28, 0).is_some(),
        "a list's first page"
    );
    assert!(
        forged(DIR_AT + 28, 1).is_some(),
        "the first list's first page"
    );
    let checkpoint = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 0,
        prev: None,
        page_entries: 3,
    };
    let bytes = write(&checkpoint, &[entry(1, 0)]);
    let ix = IndexBlock::read(&Block::read(&bytes).unwrap()).unwrap();
    assert_eq!(ix.entries_per_page(), 0, "a checkpoint has no pages");
    // flags a later writer sets (byte 57) are ignored
    let mut flagged = bytes.clone();
    flagged[57] = 0xff;
    restamp_head(&mut flagged);
    seal(&mut flagged);
    let ix = IndexBlock::read(&Block::read(&flagged).unwrap()).unwrap();
    assert_eq!(ix.entries().count(), 1, "flags unknown to the reader");
    // a later kind (byte 56) is named, from the whole block or its head
    for kind in [2, 0xff] {
        let mut later = bytes.clone();
        later[56] = kind;
        restamp_head(&mut later);
        seal(&mut later);
        let block = Block::read(&later).unwrap();
        assert_eq!(
            IndexBlock::read(&block).unwrap_err(),
            IndexError::UnknownKind(kind)
        );
        assert_eq!(
            IndexBlock::head_len(&later[..HEAD_LEN_PREFIX]).unwrap_err(),
            IndexError::UnknownKind(kind)
        );
    }
    let mut buf = vec![0u8; 4096];
    for page_entries in [0, INDEX_PAGE_ENTRIES_MAX + 1] {
        let head = IndexHead {
            kind: IndexKind::Final,
            self_offset: 0,
            prev: None,
            page_entries,
        };
        assert!(matches!(
            write_index(&mut buf, id(5), &head, &[entry(1, 0)], &[], &[]),
            Err(IndexError::Invalid(_))
        ));
    }
}

/// Where a writer before pages put the directory.
const UNPAGED_DIR_AT: usize = 60;

/// The final index of `bytes` as a writer before pages wrote it: no entries per page, a directory of 24-byte tracks
/// from byte 60, no page rows; its CRCs good.
fn unpaged(bytes: &[u8]) -> Vec<u8> {
    let ix = IndexBlock::read(&Block::read(bytes).unwrap()).unwrap();
    let tracks = ix.lists().count();
    let entries_at = UNPAGED_DIR_AT + tracks * 24;
    let mut out = bytes[..UNPAGED_DIR_AT].to_vec();
    for t in 0..tracks {
        let at = DIR_AT + t * LIST_LEN;
        // its id, then first, count and CRC past the list's kind, tree and level
        out.extend_from_slice(&bytes[at..at + 8]);
        out.extend_from_slice(&bytes[at + 12..at + 24]);
        out.extend([0; 4]);
    }
    let (from, _) = ix.list_range(&ix.lists().next().unwrap());
    out.extend_from_slice(&bytes[from..]);
    let n = out.len() as u32;
    out[8..12].copy_from_slice(&n.to_le_bytes());
    out[32..36].copy_from_slice(&(entries_at as u32).to_le_bytes());
    // its flags: bit 0 final
    out[56..58].copy_from_slice(&1u16.to_le_bytes());
    restamp_head(&mut out);
    seal(&mut out);
    out
}

/// A final index written before pages is refused, from the whole block or its head: its block reads, its index
/// doesn't.
#[test]
fn a_final_index_without_pages_is_refused() {
    let (_, bytes) = paged();
    let old = unpaged(&bytes);
    assert_eq!(
        old.len(),
        bytes.len() - 2 * (LIST_LEN - 24) - 5 * PAGE_LEN - (DIR_AT - UNPAGED_DIR_AT)
    );
    let block = Block::read(&old).unwrap();
    assert_eq!(IndexBlock::read(&block).unwrap_err(), IndexError::BadHead);
    assert_eq!(
        IndexBlock::head_len(&old[..HEAD_LEN_PREFIX]).unwrap_err(),
        IndexError::BadHead
    );
    assert_eq!(
        IndexBlock::read_head(&old).unwrap_err(),
        IndexError::BadHead
    );
}

/// A final index of two tracks, the second of series chunks on one grid with their stretch rows, its rows `lens`
/// long; its entries and the index.
fn stretched_as(lens: &RowLens) -> (Vec<IndexEntry>, Vec<u8>) {
    let mut entries = vec![entry(1, 2000)];
    entries.extend((0..7u64).map(|i| IndexEntry {
        kind: BlockKind::Series,
        range: None,
        ..entry(4, i * 64)
    }));
    let grid = crate::series::SeriesGrid::start(0, 0, exact_units::Magnitude::ONE);
    let mut rows = Vec::new();
    for e in &entries[1..] {
        assert!(StretchRow::merge(&mut rows, StretchRow::of_entry(e, grid)));
    }
    let stretches = [TrackStretches {
        track_id: TrackId::new(4),
        rows: &rows,
    }];
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 9000,
        prev: None,
        page_entries: 3,
    };
    let mut buf = vec![0u8; index_len_as(&head, &entries, &stretches, lens)];
    let n = write_index_as(&mut buf, id(5), &head, &entries, &stretches, &[], lens).unwrap();
    assert_eq!(n, buf.len());
    (entries, buf)
}

/// What one index reads to, every way: its entries, each track's list, page rows and stretch rows from the block,
/// and each track's entries, page rows and stretch rows read alone after its head. A page row's CRC, of the stored
/// entries, is left out.
fn read_every_way(bytes: &[u8]) -> Vec<String> {
    let bounds = |r: PageRow| PageRow { crc: 0, ..r };
    let block = IndexBlock::read(&Block::read(bytes).unwrap()).unwrap();
    let mut out = vec![format!("{:?}", block.entries().collect::<Vec<_>>())];
    let head_len = IndexBlock::head_len(&bytes[..HEAD_LEN_PREFIX]).unwrap();
    let head = IndexBlock::read_head(&bytes[..head_len]).unwrap();
    for list in block.lists() {
        let alone = head.list(list.track_id, list.key).unwrap();
        let (from, n) = head.list_range(&alone);
        let (rows_at, rows_n) = head.rows_range(&alone);
        let (st_at, st_n) = head.stretches_range(&alone);
        let stretches = block.stretches(&list).unwrap().map(Vec::from_iter);
        let listed = head
            .list_stretches(&alone, &bytes[st_at..st_at + st_n])
            .unwrap()
            .map(Vec::from_iter);
        assert_eq!(stretches, listed);
        out.push(format!(
            "{:?} {:?} {:?} {stretches:?} {:?}",
            (list.track_id, list.first, list.count, list.first_page),
            block.pages(&list).map(bounds).collect::<Vec<_>>(),
            head.page_rows(&alone, &bytes[rows_at..rows_at + rows_n])
                .unwrap()
                .map(bounds)
                .collect::<Vec<_>>(),
            head.list_entries(&alone, &bytes[from..from + n])
                .unwrap()
                .collect::<Vec<_>>(),
        ));
    }
    out
}

/// A later writer's index, its head, entries, directory tracks, page rows and stretch rows each longer than this
/// build's and the bytes past them set, reads as this build's own, from the block and from its head alone.
#[test]
fn a_later_writers_longer_rows_read_as_this_builds() {
    let (entries, ours) = stretched_as(&RowLens::WRITTEN);
    let later = RowLens {
        dir_at: DIR_AT + 6,
        entry: ENTRY_LEN + 9,
        list: LIST_LEN + 3,
        page: PAGE_LEN + 5,
        stretch: STRETCH_LEN + 7,
        fill: 0xa5,
    };
    let (_, theirs) = stretched_as(&later);
    assert!(theirs.len() > ours.len());
    let read = read_every_way(&ours);
    assert!(read[0].contains(&format!("{:?}", entries[3])));
    assert!(read[2].contains("StretchRow"), "{}", read[2]);
    assert_eq!(read_every_way(&theirs), read);
}

/// A head stating a row shorter than this build reads, an entry, track, page or stretch row or a fixed part, is
/// refused, from the block and from its head alone.
#[test]
fn rows_shorter_than_this_build_reads_are_refused() {
    let (_, bytes) = stretched_as(&RowLens::WRITTEN);
    for (at, min) in [
        (58, ENTRY_LEN),
        (DIR_AT_AT, DIR_AT),
        (LIST_LEN_AT, LIST_LEN),
        (PAGE_LEN_AT, PAGE_LEN),
        (STRETCH_LEN_AT, STRETCH_LEN),
    ] {
        let mut short = bytes.clone();
        short[at..at + 2].copy_from_slice(&(min as u16 - 1).to_le_bytes());
        if at != DIR_AT_AT {
            restamp_head(&mut short);
        }
        seal(&mut short);
        assert_eq!(
            IndexBlock::read(&Block::read(&short).unwrap()).err(),
            Some(IndexError::BadHead),
            "byte {at}"
        );
        assert_eq!(
            IndexBlock::read_head(&short).err(),
            Some(IndexError::BadHead),
            "byte {at}"
        );
    }
}

/// Puts to state track 3, each `(tick, item)` an entry whose item hash its item gives, 64 bytes apart.
fn puts(ticks_items: &[(i64, u64)]) -> Vec<IndexEntry> {
    (0u64..)
        .zip(ticks_items)
        .map(|(i, &(t, item))| IndexEntry {
            kind: BlockKind::Records,
            track_id: STATE_TRACK_ID,
            number: 3,
            repeat: true,
            range: None,
            first_item: ItemNum::new(item),
            count: 1,
            first_tick: t,
            last_tick: t,
            latest_end: t,
            ..entry(1, i * 64)
        })
        .collect()
}

/// A final index of `entries` in pages of 2, the put before them `before`.
fn puts_index(entries: &[IndexEntry], before: Option<PutKey>) -> Vec<u8> {
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 9000,
        prev: None,
        page_entries: 2,
    };
    let before: Vec<_> = before
        .map(|p| (ListKey::of(&entries[0]), p))
        .into_iter()
        .collect();
    let mut buf = vec![0u8; index_len(&head, entries, &[])];
    let n = write_index(&mut buf, id(5), &head, entries, &[], &before).unwrap();
    assert_eq!(n, buf.len());
    buf
}

/// Each page row of puts counts those not a copy of the put before, the first against the last of the page before
/// or the put before the block; a row with another count or first flag is refused, by the block's read and the
/// page's alike.
#[test]
fn page_rows_count_the_puts_not_a_copy() {
    let entries = puts(&[(0, 1), (0, 1), (10, 2), (10, 2), (10, 2), (20, 3), (20, 3)]);
    // the same item at another tick is not a copy
    let moved = puts(&[(5, 1)]);
    let a = PutKey::of(&entries[0]).expect("a put");
    assert_ne!(PutKey::of(&moved[0]), Some(a), "another tick");
    let counts = |bytes: &[u8]| -> Vec<(u32, bool)> {
        let ix = IndexBlock::read(&Block::read(bytes).unwrap()).unwrap();
        let list = ix.lists().next().unwrap();
        assert_eq!(list.key.state_track, 3, "the list of state track 3");
        ix.pages(&list)
            .map(|r| r.puts.expect("a page of puts states its count"))
            .map(|p| (p.fresh, p.first_copy))
            .collect()
    };
    let alone = puts_index(&entries, None);
    let want = vec![(1, false), (1, false), (1, true), (0, true)];
    assert_eq!(counts(&alone), want);
    let key = ListKey::of(&entries[0]);
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: 9000,
        prev: None,
        page_entries: 2,
    };
    let mut buf = vec![0u8; index_len(&head, &entries, &[])];
    assert_eq!(
        write_index(&mut buf, id(5), &head, &entries, &[], &[(key, a), (key, a)]),
        Err(IndexError::Invalid("puts before not by ascending key")),
        "a list named twice"
    );
    let after = puts_index(&entries, Some(a));
    assert_eq!(
        counts(&after)[0],
        (0, true),
        "the first put a copy of the put before"
    );
    assert_eq!(counts(&after)[1..], want[1..]);
    let head = IndexBlock::read_head(&alone).unwrap();
    let list = head.lists().next().unwrap();
    let (row_at, rows_len) = head.rows_range(&list);
    let rows_crc_at = DIR_AT + LIST_LEN + 32;
    for (page, at, flip) in [
        (2usize, 108usize, 1u8),
        (2, 4, 1 << 5),
        (0, 4, 1 << 5),
        (1, 4, 1 << 4),
    ] {
        let mut bytes = alone.clone();
        let field = row_at + page * PAGE_LEN + at;
        bytes[field] ^= flip;
        let rows = &bytes[row_at..row_at + rows_len];
        let rows_crc = crate::CRC.checksum(rows);
        bytes[rows_crc_at..rows_crc_at + 4].copy_from_slice(&rows_crc.to_le_bytes());
        restamp_head(&mut bytes);
        seal(&mut bytes);
        let block = Block::read(&bytes).expect("a good block");
        assert_eq!(
            IndexBlock::read(&block).err(),
            Some(IndexError::BadEntries),
            "page {page} byte {at}"
        );
        // a row that states puts without its flag is refused by the head's read already
        let alone = IndexBlock::read_head(&bytes).and_then(|ix| {
            let (from, n, _) = ix.page_range(&list, page).ok_or(IndexError::BadEntries)?;
            ix.page_entries(&list, page, &bytes[from..from + n])
                .map(|_| ())
        });
        assert_eq!(
            alone,
            Err(IndexError::BadEntries),
            "page {page} byte {at} read alone"
        );
    }
}
