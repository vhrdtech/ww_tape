#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::indexing_slicing,
    reason = "tests fail by panicking and compute expected values freely"
)]
//! A mapped read allocates per chunk opened, never per item read: the items of a chunk, read and held, allocate
//! nothing (READ-7).

use shrink_wrap::prelude::{RefVec, UNib32};
use ww_tape::payloads::{EncodedPayloads, PayloadCodec};
use ww_tape::times::EncodedTimes;
use ww_tape::{
    ALIGNMENT, ClockOrigin, ClockSpec, Definitions, EventsDef, FullVersion, ItemNum, Magnitude,
    Segment, SyncPolicy, TrackKind, TrackNum, TrackRepeat, TrackSpec, Version, clock_key,
    track_key,
};
use ww_tape_fs::mapped::MappedTape;
use ww_tape_testalloc::thread_heap_of;

/// Items per chunk.
const ITEMS: u64 = 500;

/// A clock and an events track on it, and the track's number and id.
fn defined() -> (Definitions, TrackNum, ww_tape::TrackId) {
    let mut defs = Definitions::new();
    let clock = defs
        .define_clock(ClockSpec {
            key: clock_key(0x3a, &[], 1),
            rate: Magnitude::pow10(9).into(),
            resolution: Magnitude::pow10(-9).into(),
            origin: ClockOrigin::Boot,
            label: "host",
            owner: [0; 32],
        })
        .unwrap();
    let spec = TrackSpec {
        key: track_key(0x3a, &[Segment::Index(1)]),
        clock,
        dimensions: RefVec::Slice { slice: &[] },
        items: ww_tape::Items::WireWeaver {
            api: FullVersion::new("heap_api", Version::new(0, 1, 0)),
            bundle: RefVec::Slice { slice: &[] },
            path: RefVec::Slice {
                slice: &[UNib32(1)],
            },
            keys: RefVec::Slice { slice: &[] },
            item: None,
            wire: Some(ww_tape::WireVersion::new(1, 0)),
        },
        label: "packets",
        repeat: TrackRepeat::Stream,
        kind: TrackKind::Events(EventsDef::INSTANTS),
        relations: RefVec::Slice { slice: &[] },
        defined_twice: false,
        owner: [0; 32],
    };
    let id = spec.id();
    let track = defs.define_track(spec).unwrap();
    (defs, track, id)
}

#[test]
fn reading_items_allocates_nothing() {
    let dir = std::env::temp_dir().join(format!("ww_tape_mapped_heap_{}", std::process::id()));
    _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("packets.wwt");
    let (defs, track, id) = defined();
    let mut w = ww_tape_fs::writer::create(&path, SyncPolicy::None).unwrap();
    w.set_alignment(ALIGNMENT).unwrap();
    for k in 0..2 {
        let first = k * ITEMS;
        let starts: Vec<i64> = (first..first + ITEMS)
            .map(|i| i.cast_signed() * 10)
            .collect();
        let payloads: Vec<Vec<u8>> = (first..first + ITEMS)
            .map(|i| vec![i as u8; 100 + (i % 900) as usize])
            .collect();
        let times = EncodedTimes::encode(&starts, None, None).unwrap();
        let payloads =
            EncodedPayloads::encode_with(PayloadCodec::Raw, payloads.iter().map(Vec::as_slice))
                .unwrap();
        let head = times.head.chunk_head(id, track, ItemNum::new(first));
        let columns: Vec<_> = times.columns().chain(payloads.columns()).collect();
        w.write_chunk(&defs, &head, &columns).unwrap();
    }
    w.close().unwrap();

    let mut m = MappedTape::open(&path).unwrap();
    let entries = m.reader().track_entries(0, id).unwrap();
    let chunks: Vec<_> = entries.iter().map(|e| m.chunk(0, e).unwrap()).collect();
    let mut held = Vec::with_capacity(2 * ITEMS as usize);
    let (bytes, heap) = thread_heap_of(|| {
        let mut bytes = 0;
        for c in &chunks {
            for i in 0..c.len() {
                let item = c.item(i).unwrap();
                bytes += item.len();
                held.push(item);
            }
        }
        bytes
    });
    assert_eq!(held.len(), 2 * ITEMS as usize);
    assert!(bytes > 2 * ITEMS as usize * 100);
    assert_eq!(heap.allocations, 0, "{heap:?}");
    let first = held.first().unwrap();
    assert_eq!(**first, vec![0u8; 100][..]);
    _ = std::fs::remove_dir_all(&dir);
}
