//! Mapped reads (READ-7): items read from a mapping equal items read through `read_block`, a damaged segment is refused
//! once by name, a following reader sees appended chunks, and a file cut, replaced or rewritten is refused.

use std::path::{Path, PathBuf};

#[cfg(windows)]
use ww_tape::WriteError;
use ww_tape::index::IndexEntry;
use ww_tape::payloads::{EncodedPayloads, PayloadCodec, Payloads};
use ww_tape::times::EncodedTimes;
use ww_tape::{
    ALIGNMENT, BlockKind, Codec, ColumnKind, Integrity, ItemNum, Layout, PieceTapes, SyncPolicy,
    TapeReader, TapeWriter, TrackNum, WriterOptions,
};
#[cfg(windows)]
use ww_tape_fs::FsError;
use ww_tape_fs::mapped::{MapError, MappedTape};
use ww_tape_fs::{FileSink, FileSource};

use crate::pieces::{chunk_id, scratch};

/// Item `i`'s payload: `len(i)` bytes that tell it from every other item.
fn payload(i: u64) -> Vec<u8> {
    let len = match i % 7 {
        0 => 0,
        1 => 3,
        2 => 40_000,
        3 => 1_500,
        4 => 70_000,
        5 => 12,
        _ => 9_000,
    };
    (0..len)
        .map(|k| (i.wrapping_mul(31) ^ (k as u64).wrapping_mul(7)) as u8)
        .collect()
}

/// Bytes that lz4 shrinks: item `i` repeated.
fn compressible(i: u64) -> Vec<u8> {
    vec![i as u8; 2_000 + (i % 5) as usize * 300]
}

/// Chunk `k` of track 1: `n` items from `first`, payloads by `payload_of`, in `codec`.
fn write_chunk(
    w: &mut TapeWriter<FileSink>,
    first: u64,
    n: u64,
    payload_of: fn(u64) -> Vec<u8>,
    codec: PayloadCodec,
) {
    let starts: Vec<i64> = (first..first + n).map(|i| i as i64 * 100).collect();
    let payloads: Vec<Vec<u8>> = (first..first + n).map(payload_of).collect();
    let times = EncodedTimes::encode(&starts, None, None).unwrap();
    let payloads = EncodedPayloads::encode_with(codec, payloads.iter().map(Vec::as_slice)).unwrap();
    let head = times
        .head
        .chunk_head(chunk_id(0), TrackNum::new(1), ItemNum::new(first));
    let columns: Vec<_> = times.columns().chain(payloads.columns()).collect();
    w.write_chunk(crate::definitions::base_defs(), &head, &columns)
        .unwrap();
}

/// A new aligned file at `path` with a writer on it.
fn writer(path: &Path) -> TapeWriter<FileSink> {
    let mut w = ww_tape_fs::writer::create(path, SyncPolicy::None).unwrap();
    w.set_alignment(ALIGNMENT).unwrap();
    w
}

/// A closed aligned file of 6 raw chunks of 12 items and 2 lz4 chunks of 30.
pub(crate) fn closed_file(name: &str) -> PathBuf {
    let path = scratch(name).join("tape.wwt");
    let mut w = writer(&path);
    let mut first = 0;
    for _ in 0..6 {
        write_chunk(&mut w, first, 12, payload, PayloadCodec::Raw);
        first += 12;
    }
    for _ in 0..2 {
        write_chunk(
            &mut w,
            first,
            30,
            compressible,
            PayloadCodec::Named(Codec::LZ4),
        );
        first += 30;
    }
    w.close().unwrap();
    path
}

/// Track 1's chunk entries in piece 0.
pub(crate) fn entries(r: &TapeReader<FileSource>) -> Vec<IndexEntry> {
    r.track_entries(0, chunk_id(0)).unwrap()
}

/// Every item's payload of the chunk of `entry`, read through `read_block`.
pub(crate) fn read_items(r: &TapeReader<FileSource>, entry: &IndexEntry) -> Vec<Vec<u8>> {
    let mut buf = Vec::new();
    let b = r.read_block(0, entry, &mut buf).unwrap();
    let c = b.chunk().unwrap();
    let p = Payloads::read(&c).unwrap().unwrap();
    p.iter().map(|it| it.bytes.to_vec()).collect()
}

/// The chunk of `entry` read from `m` gives the items `read_block` gives, by its entry and by its offset; whether its
/// payloads column is lz4.
fn same_items(m: &mut MappedTape, r: &TapeReader<FileSource>, e: &IndexEntry) -> bool {
    let want = read_items(r, e);
    let c = m.chunk(0, e).unwrap();
    assert_eq!(c.first_item(), e.first_item);
    assert_eq!(c.len(), want.len());
    for (i, w) in want.iter().enumerate() {
        assert_eq!(
            &*c.item(i).unwrap(),
            w.as_slice(),
            "item {i} of the chunk at {}",
            e.offset
        );
    }
    let by_offset = m.chunk_at(c.offset()).unwrap();
    assert_eq!(
        &*by_offset.item(want.len() - 1).unwrap(),
        want.last().unwrap().as_slice()
    );
    assert!(matches!(
        c.item(want.len()),
        Err(MapError::NoItem { index, .. }) if index == want.len()
    ));
    let payloads = c.chunk().unwrap().find(ColumnKind::Payloads, 0).unwrap();
    if payloads.codec == Codec::LZ4 {
        return true;
    }
    // a raw payloads column is read in place: an item lies where the ones before it end in the column
    let col = c.column(ColumnKind::Payloads, 0).unwrap().unwrap();
    let first = want.iter().position(|w| !w.is_empty()).unwrap();
    let before: usize = want[..first].iter().map(Vec::len).sum();
    assert_eq!(
        c.item(first).unwrap().as_ptr(),
        col.as_ptr().wrapping_add(before)
    );
    false
}

#[test]
fn items_read_from_a_mapping_equal_items_read_through_read() {
    let path = closed_file("mapped_equal");
    let r = TapeReader::open(FileSource::open(&path).unwrap()).unwrap();
    let mut m = MappedTape::open(&path).unwrap();
    assert_eq!(m.sealed(), std::fs::metadata(&path).unwrap().len());
    let es = entries(&r);
    assert_eq!(es.len(), 8);
    let lz4 = es.iter().filter(|e| same_items(&mut m, &r, e)).count();
    assert_eq!(lz4, 2, "both codecs read");

    // every segment was checked once: reading everything again checks none
    let checked = m.stats().segments_checked;
    assert!(checked > 0);
    for e in &es {
        let c = m.chunk(0, e).unwrap();
        for i in 0..c.len() {
            c.item(i).unwrap();
        }
    }
    assert_eq!(m.stats().segments_checked, checked);
    assert_eq!(m.stats().segments_bad, 0);
    assert_eq!(m.stats().mappings, 1);
}

#[test]
fn an_item_outlives_its_tape_and_chunk() {
    let path = closed_file("mapped_hold");
    let r = TapeReader::open(FileSource::open(&path).unwrap()).unwrap();
    let e = entries(&r)[1];
    let want = read_items(&r, &e);
    let (item, hold) = {
        // --8<-- [start:mapped]
        let mut m = MappedTape::open(&path).unwrap();
        let c = m.chunk(0, &e).unwrap();
        // item 2's payload, a slice of the mapping; its segments are checked now, once
        let item = c.item(2).unwrap();
        // what a decoder keeps until it frees the buffer
        let hold = item.hold();
        // --8<-- [end:mapped]
        (item, hold)
    };
    assert_eq!(&*item, want[2].as_slice());
    drop(hold);
    assert_eq!(&*item.clone(), want[2].as_slice());
}

/// The file offset of byte `at` of the payload of the chunk of `entry`.
pub(crate) fn payload_byte(r: &TapeReader<FileSource>, entry: &IndexEntry, at: usize) -> u64 {
    let mut buf = Vec::new();
    let b = r.read_block(0, entry, &mut buf).unwrap();
    let c = b.chunk().unwrap();
    assert!(c.segment_count() >= 3, "the chunk spans three segments");
    r.pieces()[0].start + entry.offset + (c.payload_offset() + at) as u64
}

#[test]
fn a_damaged_segment_is_refused_once_by_name() {
    let path = closed_file("mapped_damaged");
    let r = TapeReader::open(FileSource::open(&path).unwrap()).unwrap();
    // the first chunk: items 0 to 11, about 220 KiB of payload in four segments
    let e = entries(&r)[0];
    let want = read_items(&r, &e);
    let flip = payload_byte(&r, &e, (1 << 16) + 100);
    drop(r);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[flip as usize] ^= 0x40;
    std::fs::write(&path, &bytes).unwrap();

    let mut m = MappedTape::open(&path).unwrap();
    let c = m.chunk(0, &e).unwrap();
    // items 0 to 3 end before byte 64 KiB + 100 of the payload (the times and lengths columns come first)
    let mut refused = Vec::new();
    for (i, w) in want.iter().enumerate() {
        match c.item(i) {
            Ok(b) => assert_eq!(&*b, w.as_slice()),
            Err(MapError::Segment {
                path: p,
                offset,
                segment,
            }) => {
                assert_eq!(&*p, path.as_path());
                assert_eq!(offset, c.offset());
                assert_eq!(segment, 1);
                refused.push(i);
            }
            Err(e) => panic!("item {i}: {e}"),
        }
    }
    assert!(!refused.is_empty() && refused.len() < want.len());
    let stats = m.stats();
    assert_eq!(stats.segments_bad, 1);

    // refused again, by its name, without a second check
    let again = c.item(refused[0]).unwrap_err();
    let text = again.to_string();
    assert!(text.contains("segment 1 of the chunk at byte"), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    let c2 = m.chunk(0, &e).unwrap();
    assert!(c2.item(refused[0]).is_err());
    assert_eq!(m.stats(), stats);
}

#[test]
fn a_following_reader_sees_appended_chunks() {
    let path = scratch("mapped_follow").join("tape.wwt");
    let mut w = writer(&path);
    write_chunk(&mut w, 0, 12, payload, PayloadCodec::Raw);
    write_chunk(&mut w, 12, 12, payload, PayloadCodec::Raw);
    w.sync().unwrap();

    let mut m = MappedTape::open(&path).unwrap();
    let first = entries(m.reader());
    assert_eq!(first.len(), 2);
    let early = m.chunk(0, &first[1]).unwrap().item(4).unwrap();
    assert_eq!(&*early, payload(16).as_slice());
    assert!(!m.refresh().unwrap(), "nothing written since");

    // past the room the first mapping reserved: a second mapping, the first one held by `early`
    let big = |i: u64| vec![(i % 251) as u8; 1 << 20];
    let mut next = 24;
    let mut seen = 2;
    for round in 0..4 {
        for _ in 0..5 {
            write_chunk(&mut w, next, 4, big, PayloadCodec::Raw);
            next += 4;
        }
        w.sync().unwrap();
        assert!(m.refresh().unwrap(), "round {round}: grown");
        let es = entries(m.reader());
        assert!(es.len() > seen, "round {round}: new chunks");
        seen = es.len();
        let last = es.last().unwrap();
        let c = m.chunk(0, last).unwrap();
        let n = c.len() as u64;
        let first = c.first_item().get();
        assert_eq!(
            &*c.item(n as usize - 1).unwrap(),
            big(first + n - 1).as_slice()
        );
        assert!(m.sealed() <= std::fs::metadata(&path).unwrap().len());
    }
    assert!(m.stats().mappings >= 2, "outgrew the first mapping");
    assert_eq!(
        &*early,
        payload(16).as_slice(),
        "an item of the first mapping still reads"
    );

    w.close().unwrap();
    assert!(m.refresh().unwrap());
    assert!(m.reader().pieces()[0].is_closed());
    assert_eq!(m.sealed(), std::fs::metadata(&path).unwrap().len());
    drop((m, early));
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_block_past_the_sealed_bytes_is_not_mapped() {
    let path = closed_file("mapped_unsealed");
    let mut m = MappedTape::open(&path).unwrap();
    let past = m.sealed();
    assert!(matches!(
        m.chunk_at(past),
        Err(MapError::Unsealed { offset, .. }) if offset == past
    ));
    // a block that isn't a chunk, and an offset inside a block
    assert!(matches!(m.chunk_at(0), Err(MapError::Block { .. })));
    let e = entries(m.reader())[0];
    assert!(matches!(
        m.chunk_at(e.offset + 1),
        Err(MapError::Block { .. })
    ));
}

#[cfg(unix)]
#[test]
fn a_cut_file_is_refused() {
    let path = closed_file("mapped_cut");
    let mut m = MappedTape::open(&path).unwrap();
    let e = entries(m.reader())[0];
    let item = m.chunk(0, &e).unwrap().item(1).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 100)
        .unwrap();
    assert!(
        matches!(m.refresh(), Err(MapError::Shrunk { was, now, .. }) if was == len && now == len - 100)
    );
    assert!(matches!(m.chunk(0, &e), Err(MapError::Refused { .. })));
    assert!(matches!(m.refresh(), Err(MapError::Refused { .. })));
    assert_eq!(&*item, payload(1).as_slice(), "what was handed out stays");
}

/// Windows refuses to cut a file below a mapping of it: the cut fails, the mapped bytes stay, and once the last hold
/// is gone the file can be cut.
#[cfg(windows)]
#[test]
fn a_mapped_file_is_not_cut() {
    /// `ERROR_USER_MAPPED_FILE`
    const USER_MAPPED_FILE: i32 = 1224;
    let path = closed_file("mapped_cut");
    let mut m = MappedTape::open(&path).unwrap();
    let e = entries(m.reader())[0];
    let item = m.chunk(0, &e).unwrap().item(1).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    let cut = |to| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(to)
    };
    let refused = cut(len - 100).unwrap_err();
    assert_eq!(refused.raw_os_error(), Some(USER_MAPPED_FILE), "{refused}");
    assert!(!m.refresh().unwrap(), "the file is as it was");
    assert_eq!(&*item, payload(1).as_slice());
    drop(m);
    assert!(cut(len - 100).is_err(), "the item holds the mapping");
    drop(item);
    cut(len - 100).unwrap();
}

#[test]
fn a_replaced_file_is_refused() {
    let path = closed_file("mapped_replaced");
    let other = closed_file("mapped_replacing");
    let mut m = MappedTape::open(&path).unwrap();
    std::fs::rename(&other, &path).unwrap();
    assert!(matches!(m.refresh(), Err(MapError::Replaced { .. })));
}

/// A seal writes a closed piece's blocks over themselves and its head last: a refresh after it refuses the file. The
/// chunks of a piece written without payload CRCs read unchecked before it.
#[test]
fn a_sealed_piece_is_refused_as_rewritten() {
    let dir = scratch("mapped_sealed");
    let (_, bytes) = crate::range_hash::write_at(PieceTapes::Each, 0x3a9, Integrity::None);
    let path = dir.join("piece.wwt");
    std::fs::write(&path, &bytes[0]).unwrap();
    let mut m = MappedTape::open(&path).unwrap();
    assert_eq!(m.reader().head(0).unwrap().integrity(), Integrity::None);
    let chunk = m
        .reader()
        .entries(0)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == BlockKind::Events)
        .unwrap();
    let c = m.chunk(0, &chunk).unwrap();
    let before: Vec<Vec<u8>> = (0..c.len()).map(|i| c.item(i).unwrap().to_vec()).collect();
    assert_eq!(m.stats().segments_checked, 0, "no CRCs to check");

    std::thread::sleep(std::time::Duration::from_millis(10));
    ww_tape_fs::writer::seal(&path, None).unwrap();
    let r = m.refresh();
    assert!(
        matches!(r, Err(MapError::Rewritten { piece: 0, .. })),
        "{r:?}"
    );
    let after: Vec<Vec<u8>> = (0..c.len()).map(|i| c.item(i).unwrap().to_vec()).collect();
    assert_eq!(before, after, "a seal writes payloads as they were");

    // a new tape maps the sealed file while the old mapping lives in `c`, and checks its payload CRCs now
    let mut sealed = MappedTape::open(&path).unwrap();
    assert_eq!(
        sealed.reader().head(0).unwrap().integrity(),
        Integrity::Full
    );
    let chunk = sealed
        .reader()
        .entries(0)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == BlockKind::Events)
        .unwrap();
    let c2 = sealed.chunk(0, &chunk).unwrap();
    let again: Vec<Vec<u8>> = (0..c2.len())
        .map(|i| c2.item(i).unwrap().to_vec())
        .collect();
    assert_eq!(before, again);
    assert!(sealed.stats().segments_checked > 0);
    assert_eq!(sealed.stats().segments_bad, 0);
}

/// The torn end a crash leaves (a block cut off mid-write) stays outside the sealed bytes: a resume cuts it, so it is
/// never read through the mapping. Windows refuses the cut while the file is mapped ([FsError::Mapped]).
#[test]
fn a_torn_end_stays_outside_the_mapping() {
    let path = scratch("mapped_torn").join("tape.wwt");
    let mut w = writer(&path);
    write_chunk(&mut w, 0, 12, payload, PayloadCodec::Raw);
    w.sync().unwrap();
    let mut m = MappedTape::open(&path).unwrap();
    let sealed = m.sealed();
    let last = *entries(m.reader()).last().unwrap();
    assert_eq!(sealed, last.offset + u64::from(last.len));

    // the writer crashes, then the chunk block again, its second half missing; on Windows the writer's open would
    // refuse a second open to write
    drop(w);
    let bytes = std::fs::read(&path).unwrap();
    let block = &bytes[last.offset as usize..][..last.len as usize];
    let torn_at = bytes.len() as u64;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut f, &block[..block.len() / 2]).unwrap();
    drop(f);
    assert!(
        !m.refresh().unwrap(),
        "the file grew, its sealed bytes didn't"
    );
    assert_eq!(m.sealed(), sealed);
    assert!(matches!(
        m.chunk_at(torn_at),
        Err(MapError::Unsealed { .. })
    ));

    // a resume cuts the torn end and writes on after it; on Unix while the sealed bytes are mapped
    let item = m.chunk(0, &last).unwrap().item(2).unwrap();
    let options = WriterOptions {
        layout: Layout::ALIGNED,
        ..WriterOptions::default()
    };
    // Windows refuses to cut a mapped file: the resume is refused until the tape and its last hold are gone
    #[cfg(windows)]
    {
        let torn_len = std::fs::metadata(&path).unwrap().len();
        let r = ww_tape_fs::writer::resume(&path, options.clone());
        assert!(
            matches!(&r, Err(WriteError::Sink { error: FsError::Mapped(p), .. }) if *p == path),
            "{:?}",
            r.err()
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), torn_len);
        assert_eq!(&*item, payload(2).as_slice());
        drop(m);
        drop(item);
    }
    let (mut w, _) = ww_tape_fs::writer::resume(&path, options).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), torn_at);
    write_chunk(&mut w, 12, 12, payload, PayloadCodec::Raw);
    w.close().unwrap();
    #[cfg(unix)]
    assert_eq!(&*item, payload(2).as_slice());
    let mut again = MappedTape::open(&path).unwrap();
    let es = entries(again.reader());
    assert_eq!(es.len(), 2);
    assert_eq!(
        &*again.chunk(0, &es[1]).unwrap().item(3).unwrap(),
        payload(15).as_slice()
    );
}
