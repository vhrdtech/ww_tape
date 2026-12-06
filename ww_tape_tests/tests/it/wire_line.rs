//! Stored types on a stable wire line (TRACK-14): a writer refuses a track or a typed item whose type's crate is on
//! WireWeaver's design line `w0` or states no wire version, and a reader checks the line a track states.

use shrink_wrap::prelude::*;
use ww_tape::{
    Describe, DescribeError, EventsDef, FullVersion, Items, Segment, Slot, TapeReader, TrackDef,
    TrackKind, TrackNum, TrackRepeat, TypeRef, TypedItem, Version, WireLineError, WireVersion,
    WriteError, track_key,
};

use crate::definitions::{CLOCK, begin, options, write_on};

/// `record::Format` of crate `runs` 0.3.0 on `wire`.
fn format_type(wire: Option<WireVersion>) -> TypeRef<'static> {
    TypeRef {
        bundle: RefVec::Slice { slice: &[] },
        krate: FullVersion::new("runs", Version::new(0, 3, 0)),
        path: "record::Format",
        wire,
    }
}

/// Events track 2 on [CLOCK] whose items are `items`.
fn typed_track(items: Items<'static>) -> Describe<'static> {
    Describe::Track(TrackDef {
        number: TrackNum::new(2),
        key: track_key(0x31, &[Segment::Name("run.format")]),
        clock: ww_tape::ClockNum::new(CLOCK),
        dimensions: RefVec::Slice { slice: &[] },
        items,
        label: "run.format",
        repeat: TrackRepeat::Stream,
        kind: TrackKind::Events(EventsDef::INSTANTS),
        relations: RefVec::Slice { slice: &[] },
        owner: [0; 32],
        defined_twice: false,
    })
}

/// The error a writer gives for `runs`' type stated on `wire`.
fn refused(wire: Option<WireVersion>) -> WireLineError {
    WireLineError {
        krate: "runs".to_owned(),
        version: "0.3.0".to_owned(),
        path: "record::Format".to_owned(),
        wire,
        read: None,
    }
}

/// A track of a type on `w0`, or of a type that states no wire version, is refused with an error naming the crate,
/// its version and the rule; the track takes no number, and a later track on `w1.0` takes number 2.
#[test]
fn a_track_of_a_design_line_type_is_refused() {
    let mut w = begin(&options(u64::MAX));
    for wire in [Some(WireVersion::new(0, 2)), None] {
        let error = w
            .define(&typed_track(Items::ShrinkWrap(format_type(wire))))
            .unwrap_err();
        assert_eq!(
            error,
            DescribeError::WireLine {
                track: Some(TrackNum::new(2)),
                error: refused(wire),
            }
        );
        let stated = wire.map_or("with no wire version stated".to_owned(), |w| {
            format!("on wire {w}")
        });
        assert_eq!(
            error.to_string(),
            format!(
                "track 2: type record::Format of crate runs 0.3.0 {stated}: a stored type comes from a crate \
                 on wire w1.0 or later (WireWeaver's rule for stored types)"
            )
        );
    }
    w.define(&typed_track(Items::ShrinkWrap(format_type(Some(
        WireVersion::new(1, 0),
    )))))
    .unwrap();
}

/// A WireWeaver stream's values go by the API's wire version, or by the item type's where the track names one.
#[test]
fn a_stream_of_a_design_line_api_is_refused() {
    let stream = |wire, item| Items::WireWeaver {
        api: FullVersion::new("bench_api", Version::new(0, 1, 0)),
        bundle: RefVec::Slice { slice: &[] },
        path: RefVec::Slice {
            slice: &[UNib32(4)],
        },
        keys: RefVec::Slice { slice: &[] },
        item,
        wire,
    };
    let mut w = begin(&options(u64::MAX));
    let Err(DescribeError::WireLine { error, .. }) =
        w.define(&typed_track(stream(Some(WireVersion::new(0, 0)), None)))
    else {
        panic!("a stream of an API on w0 is refused");
    };
    assert_eq!(
        (error.krate.as_str(), error.path.as_str()),
        ("bench_api", "")
    );
    assert!(
        error
            .to_string()
            .starts_with("the stream values of crate bench_api 0.1.0 on wire w0.0"),
        "{error}"
    );
    // the item type decides where there is one
    let item = Some(format_type(Some(WireVersion::new(0, 1))));
    assert!(matches!(
        w.define(&typed_track(stream(Some(WireVersion::new(1, 0)), item))),
        Err(DescribeError::WireLine { .. })
    ));
    let item = Some(format_type(Some(WireVersion::new(2, 1))));
    w.define(&typed_track(stream(None, item))).unwrap();
}

/// A typed item of a type on `w0` is refused before anything is written.
#[test]
fn a_typed_item_of_a_design_line_type_is_refused() {
    let mut w = begin(&options(u64::MAX));
    let item = |wire| TypedItem {
        ty: format_type(wire),
        value: RefVec::Slice { slice: &[1, 2] },
    };
    let before = w.sink().tape().to_vec().unwrap().len();
    match w.put_item(&item(Some(WireVersion::new(0, 3)))) {
        Err(WriteError::Describe(DescribeError::WireLine { track: None, error })) => {
            assert_eq!(error, refused(Some(WireVersion::new(0, 3))));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(w.sink().tape().to_vec().unwrap().len(), before);
    assert!(w.put_item(&item(Some(WireVersion::new(1, 2)))).unwrap());
}

/// A track of a type on `w1.1` records, and its definition read back states the line: a reader of `w1.0` or `w1.4`
/// reads it, one of `w2.0` refuses it with the lines named.
#[test]
fn a_stable_line_type_records_and_reads() {
    let mut w = begin(&options(u64::MAX));
    let tape = w.sink().tape();
    w.define(&typed_track(Items::ShrinkWrap(format_type(Some(
        WireVersion::new(1, 1),
    )))))
    .unwrap();
    write_on(&mut w, 2, 0, 3);
    w.close_piece().unwrap();
    let bytes = tape.to_vec().unwrap();

    let r = TapeReader::open(&bytes[..]).unwrap();
    let defs = r.definitions_at(0, u64::MAX).unwrap();
    let held = &defs.items[&Slot::Track {
        number: TrackNum::new(2),
    }];
    let Describe::Track(t) = Describe::from_ww_bytes(&held.item).unwrap() else {
        panic!("track 2's slot holds its definition");
    };
    let stored = t.items.stored_type().unwrap();
    assert_eq!(stored.wire, Some(WireVersion::new(1, 1)));
    assert_eq!(stored.krate.crate_id, "runs");
    stored.check_read(WireVersion::new(1, 0)).unwrap();
    stored.check_read(WireVersion::new(1, 4)).unwrap();
    let error = stored.check_read(WireVersion::new(2, 0)).unwrap_err();
    assert_eq!(error.read, Some(WireVersion::new(2, 0)));
    assert_eq!(
        error.to_string(),
        "type record::Format of crate runs 0.3.0 on wire w1.1: this reader reads line w2"
    );
}

/// A number's unit types no stored byte, so a track of numbers takes a unit that states no wire version.
#[test]
fn a_unit_needs_no_wire_version() {
    let mut w = begin(&options(u64::MAX));
    let unit = TypeRef {
        bundle: RefVec::Slice { slice: &[] },
        krate: FullVersion::new("exact_units", Version::new(0, 1, 0)),
        path: "Fixed<Ampere, Micro, i32>",
        wire: None,
    };
    assert!(
        Items::numbers::<i32>(Some(unit.clone()))
            .stored_type()
            .is_none()
    );
    w.define(&typed_track(Items::numbers::<i32>(Some(unit))))
        .unwrap();
}

/// A piece written by ww_tape 0.20.0 (`data/v0.20.0/flag-and-current.wwt`, on wire line 1): a `u8` flag and an `i16`
/// current with summaries of 64 samples. Its close names its final index by kind 0 at byte 33, a kind this build
/// doesn't read: the piece is taken from a scan, and verify checks its hashes and rows, not its index. A scan on line 2
/// reads it and takes every definition; its producer states no line. Its summary blocks, with a minimum and maximum of
/// 8 bytes for an `i16`, are refused by their length, and the scan lists none.
#[test]
fn a_tape_of_release_0_20_0_reads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/it/data/v0.20.0/flag-and-current.wwt");
    let bytes = std::fs::read(path).unwrap();
    let by_tail = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(by_tail.pieces().len(), 1);
    // its final index, written before the close named its kind, is skipped
    assert_eq!(by_tail.pieces()[0].unknown_index, Some(0));
    let v = by_tail.verify(0).unwrap();
    assert_eq!((v.holds, v.final_unknown), (true, Some(0)));
    let scan = ww_tape::OpenOptions {
        medium: ww_tape::Medium::Raw,
        ..ww_tape::OpenOptions::default()
    };
    let r = TapeReader::open_with(&bytes[..], scan).unwrap();
    assert_eq!(r.pieces().len(), 1);
    let at = r.definitions_at(0, u64::MAX).unwrap();
    let producer = at.items.get(&Slot::Producer).expect("a producer");
    let Ok(Describe::Producer(p)) = Describe::from_ww_bytes(&producer.item) else {
        panic!("a producer reads")
    };
    assert_eq!(p.wire, None, "a tape of line 1 states none");
    let mut defs = ww_tape::Definitions::new();
    let held = defs
        .take_items(at.items.values().map(|s| s.item.as_slice()))
        .unwrap();
    assert_eq!(held, 3, "the clock and both tracks");
    assert!(
        !r.entries(0).unwrap().iter().any(|e| e.kind.is_summary()),
        "no summary block listed"
    );
    let mut summaries = 0;
    for at in 0..bytes.len() {
        let Some(head) = bytes.get(at..at + 12) else {
            break;
        };
        if head[..4] != ww_tape::MAGIC || !ww_tape::BlockKind::from_u8(head[5]).is_summary() {
            continue;
        }
        let len = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
        let Some(block) = bytes.get(at..at + len) else {
            continue;
        };
        assert_eq!(
            ww_tape::Block::read(block).unwrap_err(),
            ww_tape::BlockError::Summary(ww_tape_summary::SummaryError::Invalid(
                "body length differs from the head"
            )),
            "summary block at {at}"
        );
        summaries += 1;
    }
    assert!(summaries > 0, "the current's summary blocks");
}
