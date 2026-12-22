//! A checkpoint index block that is full: a writer leaves no block of the piece unlisted, and a reader finds the
//! blocks an older writer, or a crash before the next index block, left unlisted (FMT-4).

use ww_tape::index::{CHECKPOINT_ENTRIES_MAX, ENTRY_LEN, INDEX_LEN_MAX, IndexBlock};
use ww_tape::reader::Found;
use ww_tape::{
    Block, BlockId, BlockKind, GroupPut, MemPieces, PieceChain, SessionTag, TapeReader, TapeSink,
};

use crate::keyed::{KEYED, defs};
use crate::keyed_carry::{
    Model, OWNER, boundaries, chain_with, key, keys_of, piece_bytes, value, wide_options,
};
use crate::reserved::with_longer_entries;

/// Puts in a group: no divisor of a full checkpoint's entries, so one is listed in part.
const GROUP: u32 = 100;
/// Keys put before the block that asks for the checkpoint: more than one holds.
const KEYS: u32 = 9_200;

/// The blocks of `bytes`: where each starts and ends, and its kind.
fn blocks(bytes: &[u8]) -> Vec<(usize, usize, BlockKind)> {
    let ends = boundaries(bytes);
    ends.windows(2)
        .map(|w| (w[0], w[1], Block::read(&bytes[w[0]..w[1]]).unwrap().kind))
        .collect()
}

/// A piece left unclosed: [KEYS] keys in groups, no block of them asking for a checkpoint, then blocks that do.
fn written() -> (Vec<u8>, Model) {
    let defs = defs();
    let (mem, mut chain) = chain_with(wide_options());
    let mut model = Model::new();
    let all: Vec<(Vec<u8>, Vec<u8>)> = (0..KEYS).map(|n| (key(n), value(n, 0))).collect();
    for (group, at) in all.chunks(GROUP as usize).zip(0i64..) {
        let puts: Vec<GroupPut<'_>> = group
            .iter()
            .map(|(k, v)| GroupPut::key(KEYED, at, k, v))
            .collect();
        chain.put_group(&defs, &puts).unwrap();
    }
    model.extend(all);
    for n in 0..3 {
        chain
            .write_block(
                &defs,
                &crate::pieces::records(BlockId::new(SessionTag::from_u32(1), n), n as i64),
            )
            .unwrap();
    }
    drop(chain);
    (piece_bytes(&mem, 0), model)
}

/// Where the index blocks of `bytes` are.
fn indexes(bytes: &[u8]) -> Vec<(usize, usize)> {
    blocks(bytes)
        .into_iter()
        .filter(|b| b.2 == BlockKind::Index)
        .map(|b| (b.0, b.1))
        .collect()
}

/// `bytes` as an older writer left them: the full checkpoint alone, the one listing the rest never written.
fn older(bytes: &[u8]) -> Vec<u8> {
    let (at, end) = indexes(bytes)[1];
    [&bytes[..at], &bytes[end..]].concat()
}

/// The reader lists every block of the unclosed piece `bytes`, each once per record, and gives every key.
fn reads_whole(bytes: &[u8], model: &Model) {
    let r = TapeReader::open(bytes).unwrap();
    assert!(
        matches!(r.pieces()[0].found, Found::Checkpoint { .. }),
        "{:?}",
        r.pieces()[0].found
    );
    let entries = r.entries(0).unwrap();
    let mut listed: Vec<usize> = entries.iter().map(|e| e.offset as usize).collect();
    assert!(listed.is_sorted(), "in file order");
    let keys = entries
        .iter()
        .filter(|e| e.kind == BlockKind::KeyedPuts)
        .count();
    assert_eq!(keys, KEYS as usize, "each record listed once");
    listed.dedup();
    let want: Vec<usize> = blocks(bytes)
        .into_iter()
        .filter(|b| !matches!(b.2, BlockKind::Index | BlockKind::PieceHead))
        .map(|b| b.0)
        .collect();
    assert_eq!(listed, want);
    let (got, whole) = keys_of(bytes, 0);
    assert!(whole);
    assert_eq!(&got, model);
}

#[test]
fn a_writer_leaves_no_entry_waiting_after_a_full_checkpoint() {
    let (bytes, model) = written();
    let at = indexes(&bytes);
    assert_eq!(at.len(), 2, "a full checkpoint and the rest");
    assert_eq!(at[0].1, at[1].0, "one right after the other");
    let first = Block::read(&bytes[at[0].0..at[0].1]).unwrap();
    assert_eq!(
        IndexBlock::read(&first).unwrap().entries().count(),
        CHECKPOINT_ENTRIES_MAX
    );
    reads_whole(&bytes, &model);
}

#[test]
fn a_reader_finds_the_blocks_a_full_checkpoint_left_unlisted() {
    let (bytes, model) = written();
    let old = older(&bytes);
    assert_eq!(indexes(&old).len(), 1);
    reads_whole(&old, &model);
    // a crash between the two index blocks leaves the same
    let end = indexes(&old)[0].1;
    reads_whole(&old[..end], &model);
}

/// A full checkpoint of 128-byte entries holds fewer than one of [ENTRY_LEN]: full by the length its block states.
#[test]
fn a_full_checkpoint_of_longer_entries_is_seen_as_full() {
    let (bytes, model) = written();
    let (at, end) = indexes(&bytes)[0];
    let fit = (INDEX_LEN_MAX - (end - at - CHECKPOINT_ENTRIES_MAX * ENTRY_LEN)) / 128;
    assert!(fit < CHECKPOINT_ENTRIES_MAX);
    let wide = with_longer_entries(&bytes[at..end], 128 - ENTRY_LEN, fit);
    assert!(wide.len() <= INDEX_LEN_MAX && wide.len() + 128 > INDEX_LEN_MAX);
    reads_whole(&[&bytes[..at], &wide].concat(), &model);
}

/// The last block a full checkpoint lists is damaged: its entries stay, and the blocks after it are found.
#[test]
fn a_damaged_last_listed_block_hides_none_after_it() {
    let (bytes, _) = written();
    let mut old = older(&bytes);
    let at = indexes(&old)[0];
    let last = {
        let b = Block::read(&old[at.0..at.1]).unwrap();
        IndexBlock::read(&b).unwrap().entries().last().unwrap()
    };
    let hit = last.offset as usize + 40;
    old[hit] ^= 0xff;
    let r = TapeReader::open(&old[..]).unwrap();
    let entries = r.entries(0).unwrap();
    assert!(entries.iter().any(|e| e.offset == last.offset));
    let after = blocks(&bytes[..at.0])
        .into_iter()
        .filter(|b| b.0 > last.offset as usize)
        .count();
    assert!(after > 0);
    let mut found: Vec<u64> = entries
        .iter()
        .map(|e| e.offset)
        .filter(|o| *o > last.offset && *o < at.0 as u64)
        .collect();
    found.dedup();
    assert_eq!(found.len(), after);
}

/// A writer that takes up such a piece lists the blocks left over: in its next checkpoint, and in the close.
#[test]
fn a_resume_lists_the_blocks_left_unlisted() {
    let defs = defs();
    let (bytes, mut model) = written();
    let mem = MemPieces::new();
    mem.create(&0).unwrap().write_all(&older(&bytes)).unwrap();
    let (mut chain, resumed) =
        PieceChain::resume_on(mem.clone(), OWNER, 0, wide_options()).unwrap();
    assert_eq!(resumed.dropped_bytes, 0);
    chain.put_key(&defs, KEYED, 1_000, b"/q", b"after").unwrap();
    model.insert(b"/q".to_vec(), b"after".to_vec());
    chain.close().unwrap();
    let closed = piece_bytes(&mem, 0);
    assert!(
        TapeReader::open(&closed[..]).unwrap().pieces()[0]
            .close
            .is_some()
    );
    let (got, whole) = keys_of(&closed, 0);
    assert!(whole);
    assert_eq!(got, model);
}
