//! The reserved parts of the format read as the format page says: reserved block kinds in a file, reserved header flag
//! bits on blocks other than chunks, index entries longer than a reader knows, and a raw medium holding appended
//! pieces.

use crate::definitions::base_defs;
use crate::pieces::{chunk, column, records};
use ww_tape::index::{ENTRY_LEN, IndexBlock, IndexKind, IndexPolicy};
use ww_tape::{
    BlockId, BlockKind, ChainOptions, CutPolicy, FileBlocks, Layout, MemPieces, MemSink, OwnerId,
    PieceChain, PieceTapes, SyncPolicy, TapeReader, TapeWriter, TrackHash, WriterOptions,
};
use ww_tape::{Medium, OpenOptions};

fn crc32c(bytes: &[u8]) -> u32 {
    crc::Crc::<u32>::new(&crc::CRC_32_ISCSI).checksum(bytes)
}

/// Make `block`'s CRC good again.
fn reseal(block: &mut [u8]) {
    let n = block.len();
    let crc = crc32c(&block[..n - 4]);
    block[n - 4..].copy_from_slice(&crc.to_le_bytes());
}

/// The content hash a close at `end` of a piece of blocks back to back from byte 0 states: each block as it is, a
/// chunk's payload by its hash.
fn content_hash(bytes: &[u8], end: usize) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    let mut at = 0;
    while at < end {
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
        let block = &bytes[at..at + len];
        match ww_tape::Block::read(block).unwrap().chunk() {
            Some(c) => {
                let (from, to) = (c.payload_offset(), c.payload_offset() + c.payload().len());
                h.update(&block[..from]);
                h.update(&ww_tape::piece::payload_hash(c.payload()));
                h.update(&block[to..]);
            }
            None => {
                h.update(block);
            }
        }
        at += len;
    }
    *h.finalize().as_bytes()
}

/// An unclosed piece of chunks of tracks 0 and 1 and record blocks, with a checkpoint every 1 KiB; its bytes.
fn unclosed() -> Vec<u8> {
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let tape = w.sink().tape();
    w.set_index_policy(IndexPolicy {
        bytes: exact_units::Bytes::new(1024),
        interval: None,
        ..IndexPolicy::default()
    })
    .unwrap();
    let defs = base_defs();
    for k in 0..12 {
        let (h, b) = chunk(k % 2, k / 2);
        w.write_chunk(defs, &h, &column(&b)).unwrap();
        let id = w.next_id();
        w.write_block(defs, &records(id, k as i64)).unwrap();
    }
    tape.to_vec().unwrap()
}

/// The session and the seq after the last counted block of `bytes`.
fn next_id(bytes: &[u8]) -> BlockId {
    let mut rd = FileBlocks::new(bytes);
    let mut last = None;
    while let Some(b) = rd.next_block() {
        let b = b.unwrap();
        last = Some((b.session, b.seq));
    }
    let (session, seq) = last.unwrap();
    BlockId::new(session, seq + 1)
}

/// A good block of `kind` with a body of `body` bytes, as block `id`.
fn raw_block(kind: u8, id: BlockId, body: usize) -> Vec<u8> {
    let len = 32 + body + 4;
    let mut b = vec![0u8; len];
    b[..4].copy_from_slice(b"WWTP");
    b[4] = ww_tape::VERSION;
    b[5] = kind;
    b[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    b[16..24].copy_from_slice(&id.seq.to_le_bytes());
    b[24..28].copy_from_slice(&id.session.get().to_le_bytes());
    for (i, x) in b[32..32 + body].iter_mut().enumerate() {
        *x = i as u8;
    }
    reseal(&mut b);
    b
}

/// Track `t`'s range hash over all its items, as `pieces::chunk` numbers it.
fn hash_of<S: ww_tape::reader::ByteSource>(r: &TapeReader<S>, t: u64) -> ww_tape::RangeHash {
    r.range_hash(
        crate::pieces::chunk_id(t),
        OwnerId::NONE,
        ww_tape::ItemNum::new(0)..ww_tape::ItemNum::new(u64::MAX),
        TrackHash::START,
    )
    .unwrap()
}

/// A summary block of a tree this build doesn't know (byte 44), its CRC good: a block like any. A scan of the piece
/// reads past it, the index lists it with its tree byte and no track, [Summary::read] reports the tree, and a resume
/// keeps it, its close verifying.
#[test]
fn a_summary_of_an_unknown_tree_reads_as_a_block() {
    let mut w = crate::resume::begin_at(0, ww_tape::Integrity::Full);
    let defs = base_defs();
    for k in 0..4 {
        let (h, b) = chunk(k % 2, k / 2);
        w.write_chunk(defs, &h, &column(&b)).unwrap();
    }
    let id = w.next_id();
    let mut bytes = w.sink().tape().to_vec().unwrap();
    drop(w);
    let mut unknown = raw_block(BlockKind::Summary.to_u8(), id, 80);
    unknown[32..112].fill(0);
    unknown[44] = 9;
    reseal(&mut unknown);
    let at = bytes.len() as u64;
    bytes.extend(&unknown);
    bytes.extend(records(id.next(), 99));
    assert_eq!(
        ww_tape_summary::Summary::read(&unknown).err(),
        Some(ww_tape_summary::SummaryError::UnknownTree(9))
    );
    let b = ww_tape::Block::read(&unknown).unwrap();
    assert!(b.summary_head().is_none());
    assert!(ww_tape_summary::Summary::of_block(&b).is_none());
    let listed = |r: &TapeReader<&[u8]>| {
        let e = r.entries(0).unwrap();
        let e = e.iter().find(|e| e.offset == at).copied().unwrap();
        (e.kind, e.tree, e.number)
    };
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(
        r.pieces()[0].end,
        bytes.len() as u64,
        "the whole piece reads"
    );
    assert_eq!(listed(&r), (BlockKind::Summary, 9, 0));
    let mem = MemPieces::new();
    let mut sink = mem.create(&0).unwrap();
    ww_tape::sink::TapeSink::write_all(&mut sink, &bytes).unwrap();
    ww_tape::sink::TapeSink::close(&mut sink).unwrap();
    drop(sink);
    let sink = mem.reopen(&0).unwrap().unwrap();
    let (mut w, _) = TapeWriter::resume_on(sink, crate::resume::options(0)).unwrap();
    assert!(
        matches!(
            w.write_block(defs, &unknown),
            Err(ww_tape::WriteError::Input(
                ww_tape::InputError::Unknown { .. }
            ))
        ),
        "a writer takes no summary it can't check"
    );
    let (h, b) = chunk(0, 9);
    w.write_chunk(defs, &h, &column(&b)).unwrap();
    w.close().unwrap();
    let closed = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    let r = TapeReader::open(&closed[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(listed(&r), (BlockKind::Summary, 9, 0));
}

/// The closed piece `bytes` with its final index made one of `kind` (byte 56), the close naming that kind (byte 33)
/// and the close's and tail's content hash made good again.
pub(crate) fn with_final_index_of_kind(bytes: &[u8], kind: u8) -> Vec<u8> {
    let known = TapeReader::open(bytes).unwrap();
    let fin = known.pieces()[0].close.as_ref().unwrap().0.final_index;
    let at = usize::try_from(fin.unwrap()).unwrap();
    let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
    let mut unknown = bytes.to_vec();
    unknown[at + 56] = kind;
    reseal(&mut unknown[at..at + len]);
    // the close names the kind of the final index it points at
    let close_at = usize::try_from(known.pieces()[0].close_offset.unwrap()).unwrap();
    let close_len = u32::from_le_bytes(unknown[close_at + 8..close_at + 12].try_into().unwrap());
    assert_eq!(unknown[close_at + 33], 1);
    assert_eq!(
        unknown[close_at + 40..close_at + 72],
        content_hash(bytes, close_at)
    );
    unknown[close_at + 33] = kind;
    let hash = content_hash(&unknown, close_at);
    unknown[close_at + 40..close_at + 72].copy_from_slice(&hash);
    // the tail states the hash too
    let tail_at = bytes.len() - ww_tape::piece::TAIL_LEN;
    unknown[tail_at + 56..tail_at + 88].copy_from_slice(&hash);
    reseal(&mut unknown[tail_at..]);
    reseal(&mut unknown[close_at..close_at + close_len as usize]);
    unknown
}

/// A final index of a kind this build doesn't know (byte 56), its CRC good: the piece is found by its tail and names
/// the kind, its blocks come from its checkpoints, or from a scan without any, and every track reads as before.
#[test]
fn a_final_index_of_an_unknown_kind_is_skipped() {
    for checkpoint in [1024u64, 1 << 40] {
        let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        let policy = IndexPolicy {
            bytes: exact_units::Bytes::new(checkpoint),
            interval: None,
            ..IndexPolicy::default()
        };
        w.set_index_policy(policy).unwrap();
        let defs = base_defs();
        for k in 0..12 {
            let (h, b) = chunk(k % 2, k / 2);
            w.write_chunk(defs, &h, &column(&b)).unwrap();
            let id = w.next_id();
            w.write_block(defs, &records(id, k as i64)).unwrap();
        }
        w.close().unwrap();
        let bytes = tape.to_vec().unwrap();
        let known = TapeReader::open(&bytes[..]).unwrap();
        let unknown = with_final_index_of_kind(&bytes, 4);
        let r = TapeReader::open(&unknown[..]).unwrap();
        let p = &r.pieces()[0];
        assert_eq!(
            (p.found, p.unknown_index, p.end),
            (ww_tape::reader::Found::Tail, Some(4), bytes.len() as u64),
            "checkpoints every {checkpoint} bytes"
        );
        // an entry a scan makes holds no unit hash
        let entries = |r: &TapeReader<&[u8]>| {
            let mut e = r.entries(0).unwrap();
            e.sort_by_key(|e| e.offset);
            for e in &mut e {
                e.unit = ww_tape::UnitHash::NONE;
            }
            e
        };
        assert_eq!(
            entries(&r),
            entries(&known),
            "checkpoints every {checkpoint} bytes"
        );
        // a scanned chunk's unit hash is read from its head: `read` counts it
        let hash = |r: &TapeReader<&[u8]>, t| {
            let h = hash_of(r, t);
            (h.hash, h.items, h.chunks, h.skipped)
        };
        for t in 0..2 {
            assert_eq!(hash(&r, t), hash(&known, t), "track {t}");
        }
        // verify checks the hashes and track rows, not the index it can't read
        let v = r.verify(0).unwrap();
        assert_eq!(
            (v.holds, v.final_unknown),
            (true, Some(4)),
            "checkpoints every {checkpoint} bytes"
        );
        let mut rotted = unknown.clone();
        // a payload byte of the first chunk, its block's CRC made good again
        let first = r
            .entries(0)
            .unwrap()
            .into_iter()
            .find(|e| matches!(e.kind, BlockKind::Series | BlockKind::Events))
            .unwrap();
        let (at, len) = (first.offset as usize, first.len as usize);
        rotted[at + len - 8] ^= 1;
        reseal(&mut rotted[at..at + len]);
        let v = TapeReader::open(&rotted[..]).unwrap().verify(0).unwrap();
        assert!(!v.holds, "checkpoints every {checkpoint} bytes");
        // a writer going on after the close lists the whole piece in a final index of its own
        let mem = MemPieces::new();
        let mut sink = mem.create(&0).unwrap();
        ww_tape::sink::TapeSink::write_all(&mut sink, &unknown).unwrap();
        ww_tape::sink::TapeSink::close(&mut sink).unwrap();
        drop(sink);
        let sink = mem.reopen(&0).unwrap().unwrap();
        let options = WriterOptions {
            sync: SyncPolicy::None,
            index: policy,
            ..WriterOptions::default()
        };
        let (mut w, _) = TapeWriter::resume_on(sink, options).unwrap();
        let (h, b) = chunk(0, 9);
        w.write_chunk(defs, &h, &column(&b)).unwrap();
        w.close().unwrap();
        let closed = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
        let r = TapeReader::open(&closed[..]).unwrap();
        let p = &r.pieces()[0];
        assert_eq!(
            (p.found, p.unknown_index),
            (ww_tape::reader::Found::Tail, None)
        );
        let chunk = |e: &&ww_tape::index::IndexEntry| {
            matches!(e.kind, BlockKind::Series | BlockKind::Events)
        };
        let chunks = r.entries(0).unwrap().iter().filter(chunk).count();
        assert_eq!(chunks, 13, "checkpoints every {checkpoint} bytes");
        let v = r.verify(0).unwrap();
        assert!(v.holds, "checkpoints every {checkpoint} bytes: {v:?}");
    }
}

/// The newest checkpoint of an open piece of a kind this build doesn't know: the reader takes the piece from the
/// checkpoint before it and names the kind; a resume writes on after it and its close verifies.
#[test]
fn a_checkpoint_of_an_unknown_kind_is_skipped() {
    // checkpoints every 1024 bytes
    let mut w = crate::resume::begin_at(0, ww_tape::Integrity::Full);
    let tape = w.sink().tape();
    let defs = base_defs();
    for k in 0..12 {
        let (h, b) = chunk(k % 2, k / 2);
        w.write_chunk(defs, &h, &column(&b)).unwrap();
    }
    let bytes = tape.to_vec().unwrap();
    drop(w);
    // the blocks' offsets and lengths, from their headers
    let mut blocks = vec![];
    let mut at = 0;
    while at < bytes.len() {
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
        blocks.push((at, len, BlockKind::from_u8(bytes[at + 5])));
        at += len;
    }
    let checkpoints: Vec<_> = blocks.iter().filter(|b| b.2 == BlockKind::Index).collect();
    assert!(checkpoints.len() >= 2, "{} checkpoints", checkpoints.len());
    let &&(at, len, _) = checkpoints.last().unwrap();
    let mut unknown = bytes.clone();
    unknown[at + 56] = 4;
    reseal(&mut unknown[at..at + len]);
    let known = TapeReader::open(&bytes[..]).unwrap();
    let r = TapeReader::open(&unknown[..]).unwrap();
    let p = &r.pieces()[0];
    assert_eq!(
        (p.found, p.unknown_index, p.end),
        (
            ww_tape::reader::Found::Checkpoint {
                scanned: (bytes.len()
                    - checkpoints[checkpoints.len() - 2].0
                    - checkpoints[checkpoints.len() - 2].1) as u64
            },
            Some(4),
            bytes.len() as u64
        )
    );
    assert_eq!(known.pieces()[0].unknown_index, None);
    let chunks = |r: &TapeReader<&[u8]>| {
        r.entries(0)
            .unwrap()
            .iter()
            .filter(|e| matches!(e.kind, BlockKind::Series | BlockKind::Events))
            .count()
    };
    assert_eq!(chunks(&r), 12);
    let mem = MemPieces::new();
    let mut sink = mem.create(&0).unwrap();
    ww_tape::sink::TapeSink::write_all(&mut sink, &unknown).unwrap();
    ww_tape::sink::TapeSink::close(&mut sink).unwrap();
    drop(sink);
    let sink = mem.reopen(&0).unwrap().unwrap();
    let (mut w, _) = TapeWriter::resume_on(sink, crate::resume::options(0)).unwrap();
    let (h, b) = chunk(0, 9);
    w.write_chunk(defs, &h, &column(&b)).unwrap();
    w.close().unwrap();
    let closed = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    let r = TapeReader::open(&closed[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(chunks(&r), 13);
}

/// Blocks of the reserved kinds 11 and 12 (a relation's postings and dictionary) in a piece are blocks like any:
/// they read, the index lists them, the blocks after them read, and they change no track's range hash.
#[test]
fn reserved_block_kinds_read_as_blocks_and_change_no_hash() {
    let base = unclosed();
    let id = next_id(&base);
    let mut bytes = base.clone();
    bytes.extend(raw_block(11, id, 40));
    bytes.extend(raw_block(12, id.next(), 24));
    bytes.extend(records(id.next().next(), 99));
    let mut rd = FileBlocks::new(&bytes[..]);
    let mut kinds = vec![];
    while let Some(b) = rd.next_block() {
        kinds.push(b.unwrap().kind);
    }
    assert_eq!(
        kinds[kinds.len() - 3..],
        [
            BlockKind::from_u8(11),
            BlockKind::from_u8(12),
            BlockKind::Records
        ]
    );
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(r.pieces().len(), 1);
    assert_eq!(
        r.pieces()[0].end,
        bytes.len() as u64,
        "the whole piece reads"
    );
    let listed: Vec<_> = r.entries(0).unwrap().iter().map(|e| e.kind).collect();
    assert_eq!(
        listed[listed.len() - 3..],
        [
            BlockKind::from_u8(11),
            BlockKind::from_u8(12),
            BlockKind::Records
        ]
    );
    let before = TapeReader::open(&base[..]).unwrap();
    for t in 0..2 {
        assert_eq!(hash_of(&r, t), hash_of(&before, t), "track {t}");
    }
}

/// A block of a kind this reader doesn't know marked with bit 3 (`FLAG_PAYLOAD_UNCHECKED`): its CRC covers what its
/// kind says, so a reader takes it unchecked, whatever its last 4 bytes hold, skips it by its length and reads on.
/// Without bit 3 the same block with a bad CRC is damage. A known kind with bit 3 is checked whole.
#[test]
fn bit_3_on_an_unknown_kind_is_skipped_unchecked() {
    let base = unclosed();
    let id = next_id(&base);
    let mut unknown = raw_block(99, id, 40);
    unknown[6] |= ww_tape::FLAG_PAYLOAD_UNCHECKED as u8;
    // a CRC over the head only, as such a writer might compute it: not the CRC over the whole block
    let n = unknown.len();
    let head_crc = crc32c(&unknown[..40]);
    unknown[n - 4..].copy_from_slice(&head_crc.to_le_bytes());
    let b = ww_tape::Block::read(&unknown).unwrap();
    assert_eq!(
        (b.kind, b.checked(), b.body_known()),
        (BlockKind::from_u8(99), ww_tape::Checked::Unchecked, false)
    );
    let mut bytes = base.clone();
    bytes.extend(&unknown);
    bytes.extend(records(id.next(), 99));
    let mut rd = FileBlocks::new(&bytes[..]);
    let mut kinds = vec![];
    while let Some(b) = rd.next_block() {
        kinds.push(b.unwrap().kind);
    }
    assert_eq!(
        kinds[kinds.len() - 2..],
        [BlockKind::from_u8(99), BlockKind::Records]
    );
    // without bit 3 its CRC is checked
    let mut plain = unknown.clone();
    plain[6] &= !(ww_tape::FLAG_PAYLOAD_UNCHECKED as u8);
    assert_eq!(
        ww_tape::Block::read(&plain).err(),
        Some(ww_tape::BlockError::BadCrc)
    );
    // a records block marked with bit 3 is a kind this reader knows: its CRC is checked whole
    let mut known = records(id, 5);
    known[6] |= ww_tape::FLAG_PAYLOAD_UNCHECKED as u8;
    let n = known.len();
    let head_crc = crc32c(&known[..40]);
    known[n - 4..].copy_from_slice(&head_crc.to_le_bytes());
    assert_eq!(
        ww_tape::Block::read(&known).err(),
        Some(ww_tape::BlockError::BadCrc)
    );
    // so is a known kind whose body this reader doesn't read: parity, and coded records of an unknown codec
    for (kind, codec) in [(5, None), (15, Some(200))] {
        let mut b = raw_block(kind, id, 40);
        if let Some(codec) = codec {
            b[32] = codec;
        }
        b[6] |= ww_tape::FLAG_PAYLOAD_UNCHECKED as u8;
        let n = b.len();
        let head_crc = crc32c(&b[..40]);
        b[n - 4..].copy_from_slice(&head_crc.to_le_bytes());
        assert_eq!(
            ww_tape::Block::read(&b).err(),
            Some(ww_tape::BlockError::BadCrc),
            "kind {kind}"
        );
    }
}

/// Right after damage a salvage walk never goes on at a block whose CRC it can't check (bit 3 on an unknown kind):
/// it reports it as bad and goes on at the next block it can check.
#[test]
fn a_salvage_walk_never_goes_on_at_an_unchecked_block() {
    let base = unclosed();
    let id = next_id(&base);
    let mut unknown = raw_block(99, id, 40);
    unknown[6] |= ww_tape::FLAG_PAYLOAD_UNCHECKED as u8;
    let mut bytes = base.clone();
    // damage: bytes of no block, then the unchecked block, then a good one
    bytes.extend([0x5a; 37]);
    let unchecked_at = bytes.len() as u64;
    bytes.extend(&unknown);
    bytes.extend(records(id.next(), 99));
    let mut rd = FileBlocks::with_recovery(&bytes[..], ww_tape::Recovery::Resync);
    let (mut kinds, mut unverified) = (vec![], vec![]);
    while let Some(b) = rd.next_block() {
        match b {
            Ok(b) => kinds.push(b.kind),
            Err(ww_tape::FileError::Bad {
                offset,
                error: ww_tape::BlockError::Unverified,
                ..
            }) => unverified.push(offset),
            Err(_) => {}
        }
    }
    assert_eq!(unverified, [unchecked_at]);
    assert!(!kinds.contains(&BlockKind::from_u8(99)));
    assert_eq!(kinds.last(), Some(&BlockKind::Records));
    // in sync, the same walk takes it
    let mut clean = base.clone();
    clean.extend(&unknown);
    let mut rd = FileBlocks::with_recovery(&clean[..], ww_tape::Recovery::Resync);
    let mut last = None;
    while let Some(b) = rd.next_block() {
        last = Some(b.unwrap().kind);
    }
    assert_eq!(last, Some(BlockKind::from_u8(99)));
}

/// Header flag bits a reader doesn't know, and bit 3 (`FLAG_PAYLOAD_UNCHECKED`, a chunk's only), on a records block
/// and a checkpoint index block, CRCs good: the blocks read as without them.
#[test]
fn reserved_header_flags_on_other_blocks_are_not_read() {
    let base = unclosed();
    let mut bytes = base.clone();
    let mut rd = FileBlocks::new(&base[..]);
    let (mut records_at, mut index_at) = (None, None);
    while let Some(b) = rd.next_block() {
        let b = b.unwrap();
        let (kind, len) = (b.kind, b.bytes().len());
        // the offset of the block just read
        let at = rd.offset() as usize;
        match kind {
            BlockKind::Records => records_at = Some((at, len)),
            BlockKind::Index => index_at = Some((at, len)),
            _ => {}
        }
    }
    let flags = ww_tape::FLAG_PAYLOAD_UNCHECKED | 0x8000 | 0x0100;
    for (at, len) in [records_at.unwrap(), index_at.unwrap()] {
        let b = &mut bytes[at..at + len];
        let f = u16::from_le_bytes([b[6], b[7]]) | flags;
        b[6..8].copy_from_slice(&f.to_le_bytes());
        if b[5] == BlockKind::Index.to_u8() {
            let head_end = IndexBlock::head_len(b).unwrap();
            let head = crc::Crc::<u32>::new(&crc::CRC_32_ISCSI);
            let mut d = head.digest();
            d.update(&b[..28]);
            d.update(&b[32..head_end]);
            let crc = d.finalize();
            b[28..32].copy_from_slice(&crc.to_le_bytes());
        }
        reseal(b);
    }
    let mut rd = FileBlocks::new(&bytes[..]);
    let mut n = 0;
    while let Some(b) = rd.next_block() {
        b.unwrap();
        n += 1;
    }
    let mut rd = FileBlocks::new(&base[..]);
    let mut m = 0;
    while let Some(b) = rd.next_block() {
        b.unwrap();
        m += 1;
    }
    assert_eq!(n, m);
    let (r, before) = (
        TapeReader::open(&bytes[..]).unwrap(),
        TapeReader::open(&base[..]).unwrap(),
    );
    assert_eq!(r.pieces()[0].end, before.pieces()[0].end);
    assert_eq!(r.entries(0).unwrap(), before.entries(0).unwrap());
    for t in 0..2 {
        assert_eq!(hash_of(&r, t), hash_of(&before, t), "track {t}");
    }
}

/// The checkpoint index block `block` with the first `entries_max` of its entries, each `extra` bytes longer.
pub(crate) fn with_longer_entries(block: &[u8], extra: usize, entries_max: usize) -> Vec<u8> {
    let entries_at = u32::from_le_bytes(block[32..36].try_into().unwrap()) as usize;
    let mut wide = block[..entries_at].to_vec();
    let entries = block[entries_at..block.len() - 4].chunks(ENTRY_LEN);
    let listed = entries.len().min(entries_max);
    for e in entries.take(entries_max) {
        wide.extend_from_slice(e);
        wide.extend(std::iter::repeat_n(0xa5, extra));
    }
    wide.extend([0; 4]);
    let len = wide.len() as u32;
    wide[8..12].copy_from_slice(&len.to_le_bytes());
    wide[12..16].copy_from_slice(&(listed as u32).to_le_bytes());
    wide[58..60].copy_from_slice(&(ENTRY_LEN as u16 + extra as u16).to_le_bytes());
    let head = crc::Crc::<u32>::new(&crc::CRC_32_ISCSI);
    let mut d = head.digest();
    d.update(&wide[..28]);
    d.update(&wide[32..entries_at]);
    let crc = d.finalize();
    wide[28..32].copy_from_slice(&crc.to_le_bytes());
    reseal(&mut wide);
    wide
}

/// A checkpoint whose entries are longer than [ENTRY_LEN] bytes (a later writer's), the extra bytes not zero: a
/// reader takes each entry's first [ENTRY_LEN] bytes, and the piece reads as with entries of [ENTRY_LEN] bytes.
#[test]
fn index_entries_longer_than_a_reader_knows_read_end_to_end() {
    let base = unclosed();
    // the newest checkpoint, and the piece cut right after it
    let mut rd = FileBlocks::new(&base[..]);
    let mut last = None;
    while let Some(b) = rd.next_block() {
        let b = b.unwrap();
        if b.kind == BlockKind::Index {
            let block = b.bytes().to_vec();
            last = Some((rd.offset() as usize, block));
        }
    }
    let (at, block) = last.unwrap();
    let ix = IndexBlock::read(&ww_tape::Block::read(&block).unwrap()).unwrap();
    assert_eq!(ix.kind(), IndexKind::Checkpoint);
    let short = base[..at + block.len()].to_vec();
    let wide = with_longer_entries(&block, 24, usize::MAX);
    let mut long = base[..at].to_vec();
    long.extend(&wide);
    let (a, b) = (
        TapeReader::open(&short[..]).unwrap(),
        TapeReader::open(&long[..]).unwrap(),
    );
    assert!(matches!(
        b.pieces()[0].found,
        ww_tape::reader::Found::Checkpoint { .. }
    ));
    let (ea, eb) = (a.entries(0).unwrap(), b.entries(0).unwrap());
    assert_eq!(ea.len(), eb.len());
    // the index block itself is listed by neither; every block listed is the same
    assert_eq!(ea, eb);
    for t in 0..2 {
        assert_eq!(
            a.track_entries(0, crate::pieces::chunk_id(t)).unwrap(),
            b.track_entries(0, crate::pieces::chunk_id(t)).unwrap()
        );
        assert_eq!(hash_of(&a, t), hash_of(&b, t), "track {t}");
    }
}

/// A raw medium holding a chain's pieces appended in one file (an SD card's layout): the forward walk finds every
/// piece a file reader finds, each verifies, the chain is whole, and the range hashes are the same.
#[test]
fn a_raw_medium_reads_appended_pieces() {
    let options = ChainOptions {
        tapes: PieceTapes::One,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            layout: Layout::UNALIGNED.on_sd_card(),
            index: IndexPolicy {
                bytes: exact_units::Bytes::new(2048),
                interval: None,
                ..IndexPolicy::default()
            },
            producer: "reserved".to_owned(),
            ..WriterOptions::default()
        },
        cut: CutPolicy {
            chunks: exact_units::Count::new(5),
            ..CutPolicy::default()
        },
    };
    let mem = MemPieces::new();
    let mut c = PieceChain::create_on(mem.clone(), OwnerId([8; 32]), 0, &[], options).unwrap();
    let defs = base_defs();
    for k in 0..16 {
        let (h, b) = chunk(k % 2, k / 2);
        c.write_chunk(defs, &h, &column(&b)).unwrap();
    }
    let done = c.close().unwrap();
    assert!(done.len() >= 3, "{} pieces", done.len());
    let bytes = mem.get(&done[0].tape).unwrap().unwrap().to_vec().unwrap();
    let file = TapeReader::open(&bytes[..]).unwrap();
    let raw = TapeReader::open_with(
        &bytes[..],
        OpenOptions {
            medium: Medium::Raw,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    let starts = |r: &TapeReader<&[u8]>| {
        r.pieces()
            .iter()
            .map(|p| (p.start, p.end))
            .collect::<Vec<_>>()
    };
    assert_eq!(starts(&raw), starts(&file));
    assert_eq!(raw.pieces().len(), done.len());
    for i in 0..raw.pieces().len() {
        assert!(raw.verify(i).map(|v| v.holds).unwrap(), "piece {i}");
    }
    assert!(
        raw.chain().unwrap().is_whole(),
        "{:?}",
        raw.chain().unwrap()
    );
    // the raw walk lists the blocks it reads, without their unit hashes: it reads the chunks, to the same hash
    for t in 0..2 {
        let (a, b) = (hash_of(&raw, t), hash_of(&file, t));
        assert_eq!(
            (a.hash, a.items, a.chunks),
            (b.hash, b.items, b.chunks),
            "track {t}"
        );
    }
}
