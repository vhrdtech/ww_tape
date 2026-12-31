//! Pieces with a levels track that ww_tape 0.36.0, from before that track kind, really wrote on in and closed (TRACK-20).
//!
//! `data_v2/v0.36.0/levels-closed.wwt` and `levels-crashed.wwt` hold [CHUNKS] levels chunks among the chunks of a
//! series track. This version closed the first and left the second without a close; 0.36.0 then resumed each, wrote one
//! series chunk and closed it.

use std::ops::ControlFlow;

use exact_units::Magnitude;
use shrink_wrap::prelude::*;
use ww_tape::bank::{LevelsDef, SignalDef, SignalLevels};
use ww_tape::levels::{LevelsReader, LevelsStep, LevelsWriter, Planes};
use ww_tape::{
    BlockKind, ClockDef, ClockNum, ClockOrigin, Definitions, Describe, Items, MemSink, OwnerId,
    Segment, SyncPolicy, TapeReader, TapeWriter, TrackDef, TrackKind, TrackNum, WriterOptions,
    clock_key, track_key,
};

use crate::definitions::{CLOCK, hold, numbers_of, track};

const PINS: TrackNum = TrackNum::new(2);
const CHUNKS: i64 = 20;
const TAPES: [(&str, &[u8]); 2] = [
    (
        "closed",
        include_bytes!("data_v2/v0.36.0/levels-closed.wwt"),
    ),
    (
        "crashed",
        include_bytes!("data_v2/v0.36.0/levels-crashed.wwt"),
    ),
];

/// The bank of both tapes: a strobe and a byte of four levels.
fn defs() -> Definitions {
    let signal = |width, levels| SignalDef {
        width: UNib32(width),
        levels,
        type_name: "",
        value_names: UNib32(0),
    };
    let signals = [signal(1, SignalLevels::Two), signal(8, SignalLevels::Four)];
    let Describe::Track(t) = track(PINS.get(), CLOCK) else {
        unreachable!("track() gives a track")
    };
    let pins = TrackDef {
        key: track_key(0x9e, &[Segment::Name("pins")]),
        items: Items::RawBytes,
        kind: TrackKind::Levels(LevelsDef {
            signals: RefVec::Slice { slice: &signals },
            scopes: RefVec::Slice { slice: &[] },
            names: RefVec::Slice { slice: &[] },
            value_names: RefVec::Slice { slice: &[] },
            early: 0,
        }),
        ..t
    };
    let clock = Describe::Clock(ClockDef {
        number: ClockNum::new(CLOCK),
        key: clock_key(0xad, &[], 1),
        rate: Magnitude::pow10(9).into(),
        resolution: Magnitude::pow10(-9).into(),
        origin: ClockOrigin::Boot,
        label: "host",
        owner: [0; 32],
    });
    let batch = [clock, Describe::Track(pins)];
    let mut defs = Definitions::with_numbers(numbers_of(&batch));
    hold(&mut defs, &batch).unwrap();
    defs
}

/// What chunk `chunk` holds: a pulse of the strobe, and the byte.
fn pulse(chunk: i64) -> ([i64; 3], u64) {
    let at = chunk * 100;
    ([at, at + 10, at + 11], (chunk as u64 * 37) & 0xff)
}

/// `tape` holds every change of `chunks` chunks, and verify says that it holds.
fn whole(tape: &[u8], chunks: i64, name: &str) {
    let r = TapeReader::open(tape).unwrap();
    let (id, _) = defs().track_identity(PINS).unwrap();
    let pins = LevelsReader::open(&r, id, OwnerId::NONE).unwrap();
    assert_eq!(pins.chunks().len() as i64, chunks, "{name}");
    let mut lost = 0;
    pins.damage(|_| {
        lost += 1;
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(lost, 0, "{name}");
    let (mut strobe, mut bytes) = (Vec::new(), Vec::new());
    pins.steps(0, 0..i64::MAX, |s| {
        if let LevelsStep::Changes { ticks, .. } = s {
            strobe.extend_from_slice(ticks);
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    pins.steps(1, 0..i64::MAX, |s| {
        if let LevelsStep::Changes { levels, .. } = s {
            bytes.extend_from_slice(levels.value);
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    // a writer that goes on knows no level: the strobe's 0 at its start is said again, any other is a change only once
    let first = |c: &i64| *c == 0 || *c == CHUNKS;
    let ticks = |c| {
        let from = usize::from(!first(&c));
        pulse(c).0.into_iter().skip(from)
    };
    assert_eq!(
        strobe,
        (0..chunks).flat_map(ticks).collect::<Vec<_>>(),
        "{name}"
    );
    assert_eq!(
        bytes,
        (0..chunks).map(|c| pulse(c).1).collect::<Vec<_>>(),
        "{name}"
    );
    assert!(r.verify(0).unwrap().holds, "{name}");
}

#[test]
fn a_piece_closed_by_0_36_0_loses_no_change() {
    for (name, tape) in TAPES {
        whole(tape, CHUNKS, name);
    }
}

#[test]
fn a_writer_goes_on_after_0_36_0_and_closes_with_the_track() {
    let defs = defs();
    for (name, tape) in TAPES {
        for more in [0, 1, 20] {
            let mut sink = MemSink::new();
            ww_tape::TapeSink::write_all(&mut sink, tape).unwrap();
            let kept = sink.tape();
            let options = WriterOptions {
                sync: SyncPolicy::None,
                ..WriterOptions::default()
            };
            let (mut to, _) = TapeWriter::resume_on(sink, options).unwrap();
            let r = TapeReader::open(tape).unwrap();
            let (id, _) = defs.track_identity(PINS).unwrap();
            let mut w = LevelsWriter::new(&defs, PINS, CHUNKS * 100, 1 << 20).unwrap();
            w.go_on(&LevelsReader::open(&r, id, OwnerId::NONE).unwrap(), 0)
                .unwrap();
            for c in CHUNKS..CHUNKS + more {
                let (ticks, byte) = pulse(c);
                let b = w.builder();
                b.push(0, &ticks, Planes::of_value(&[0, 1, 0])).unwrap();
                b.push(1, &ticks[1..2], Planes::of_value(&[byte])).unwrap();
                w.end_chunk(&mut to, &defs, (c + 1) * 100).unwrap();
            }
            w.end_piece(&mut to, &defs).unwrap();
            to.close().unwrap();
            let tape = kept.to_vec().unwrap();
            let name = format!("{name}, {more} more");
            whole(&tape, CHUNKS + more, &name);
            if more > 0 {
                let r = TapeReader::open(&tape[..]).unwrap();
                let (_, rows) = r.pieces()[0].close.as_ref().unwrap();
                let row = rows.iter().find(|r| r.track_id == id).unwrap();
                assert_eq!(i64::from(row.chunks), CHUNKS + more, "{name}");
            }
        }
    }
}

/// A levels track without a row is an older writer's close only while its chunks are whole.
#[test]
fn a_damaged_chunk_in_a_piece_closed_by_0_36_0_is_told() {
    for (name, tape) in TAPES {
        let r = TapeReader::open(tape).unwrap();
        let (id, _) = defs().track_identity(PINS).unwrap();
        let entries = r.track_entries(0, id).unwrap();
        let of_levels = |e: &&ww_tape::index::IndexEntry| e.kind == BlockKind::Levels;
        let e = entries.iter().filter(of_levels).nth(7).unwrap();
        let mut bad = tape.to_vec();
        bad[(e.offset + u64::from(e.len)) as usize - 20] ^= 1;
        let r = TapeReader::open(&bad[..]).unwrap();
        assert!(!r.verify(0).unwrap().holds, "{name}");
        let pins = LevelsReader::open(&r, id, OwnerId::NONE).unwrap();
        let mut lost = 0;
        pins.damage(|_| {
            lost += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
        assert!(lost > 0, "{name}");
    }
}
