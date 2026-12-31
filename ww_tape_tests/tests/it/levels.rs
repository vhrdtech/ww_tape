//! Levels tracks: a bank of digital signals written through a tape and read again, over chunks, pieces, resumes and
//! damage (TRACK-20).

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use shrink_wrap::prelude::*;
use ww_tape::bank::{BankError, LevelsDef, ScopeDef, SignalDef, SignalLevels, SignalName};
use ww_tape::index::IndexPolicy;
use ww_tape::levels::{
    GapCause, LEVELS_CHANGES_DEFAULT, LevelAt, LevelBuf, LevelsLost, LevelsReader, LevelsStep,
    LevelsWriter, Planes, SUMMARY_CHUNKS, Strength,
};
use ww_tape::{
    Block, ChainOptions, Definitions, Describe, DescribeError, Items, MemPieces, MemSink, OwnerId,
    PieceChain, SyncPolicy, TapeReader, TapeWriter, TrackDef, TrackKind, TrackNum, WriterOptions,
};

use crate::definitions::{CLOCK, base_defs, hold, track};

const PINS: TrackNum = TrackNum::new(10);
/// The tests' bank: wires and levels.
const SIGNALS: [(u32, SignalLevels); 6] = [
    (1, SignalLevels::Two),
    (1, SignalLevels::Four),
    (1, SignalLevels::Nine),
    (8, SignalLevels::Four),
    (64, SignalLevels::Two),
    (70, SignalLevels::Nine),
];

fn signal((width, levels): (u32, SignalLevels)) -> SignalDef<'static> {
    SignalDef {
        width: UNib32(width),
        levels,
        type_name: "",
        value_names: UNib32(0),
    }
}

/// Hands `use_it` the definition of levels track [PINS] of `signals`.
fn with_def<R>(signals: &[SignalDef<'_>], use_it: impl FnOnce(TrackDef<'_>) -> R) -> R {
    let Describe::Track(t) = track(PINS.get(), CLOCK) else {
        unreachable!("track() gives a track")
    };
    use_it(TrackDef {
        items: Items::RawBytes,
        kind: TrackKind::Levels(LevelsDef {
            signals: RefVec::Slice { slice: signals },
            scopes: RefVec::Slice { slice: &[] },
            names: RefVec::Slice { slice: &[] },
            value_names: RefVec::Slice { slice: &[] },
            early: 0,
        }),
        ..t
    })
}

fn defs_of(signals: &[(u32, SignalLevels)]) -> Definitions {
    let signals: Vec<_> = signals.iter().copied().map(signal).collect();
    let mut defs = base_defs().clone();
    with_def(&signals, |t| hold(&mut defs, &[Describe::Track(t)])).unwrap();
    defs
}

fn defs() -> Definitions {
    defs_of(&SIGNALS)
}

/// A level as its four planes.
type Level = [Vec<u64>; 4];
/// The nine levels' codes, those of two and four levels first.
const CODES: [u64; 9] = [0, 1, 2, 3, 4, 5, 7, 11, 15];

fn planes(l: &Level) -> Planes<'_> {
    Planes {
        value: &l[0],
        other: Some(&l[1]),
        strength: Some(Strength {
            weak: &l[2],
            special: &l[3],
        }),
    }
}

fn owned(p: Planes<'_>, i: usize, words: usize) -> Level {
    let part = p.part(i, 1, words).unwrap();
    let plane = |p: Option<&[u64]>| p.map_or(vec![0; words], <[u64]>::to_vec);
    [
        plane(Some(part.value)),
        plane(part.other),
        plane(part.strength.map(|s| s.weak)),
        plane(part.strength.map(|s| s.special)),
    ]
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % n
    }

    fn level(&mut self, signal: usize) -> Level {
        let (width, levels) = SIGNALS[signal];
        let codes = match levels {
            SignalLevels::Two => 2,
            SignalLevels::Four => 4,
            _ => 9,
        };
        let mut l = [(); 4].map(|()| vec![0; width.div_ceil(64) as usize]);
        for w in 0..width as usize {
            let n = if self.below(8) == 0 { codes } else { 2 };
            let code = CODES[self.below(n) as usize];
            for (p, plane) in l.iter_mut().enumerate() {
                plane[w / 64] |= (code >> p & 1) << (w % 64);
            }
        }
        l
    }
}

/// What a signal does: a level, or None and the cause where it is not known from there on.
type Event = (i64, Result<Level, GapCause>);

/// What was given to a writer, by signal.
#[derive(Clone, Debug)]
struct Given {
    signals: Vec<Vec<Event>>,
    at: i64,
}

impl Given {
    fn new() -> Self {
        Self {
            signals: vec![Vec::new(); SIGNALS.len()],
            at: 0,
        }
    }

    /// Give `w` `n` random changes and gaps; several at one tick, also of one signal.
    fn fill(&mut self, r: &mut Rng, w: &mut LevelsWriter, n: usize) {
        for _ in 0..n {
            self.at += [0, 0, 1, 7, 1000][r.below(5) as usize];
            let signal = r.below(SIGNALS.len() as u64) as usize;
            let told = &mut self.signals[signal];
            if r.below(40) == 0 {
                w.builder()
                    .gap(signal as u32, self.at, GapCause::DROPPED)
                    .unwrap();
                if told.last().is_some_and(|t| t.1.is_ok()) {
                    told.push((self.at, Err(GapCause::DROPPED)));
                }
                continue;
            }
            let level = r.level(signal);
            w.builder()
                .push(signal as u32, &[self.at], planes(&level))
                .unwrap();
            if told.last().is_none_or(|t| t.1.as_ref() != Ok(&level)) {
                told.push((self.at, Ok(level)));
            }
        }
    }
}

/// The levels track of `tape`.
macro_rules! pins {
    ($tape:expr) => {{
        let (id, _) = defs().track_identity(PINS).unwrap();
        LevelsReader::open($tape, id, OwnerId::NONE).unwrap()
    }};
}

/// Everything signal `signal` does in `ticks`: changes and gaps, and apart the levels a frame says.
fn steps<S: ww_tape::ByteSource>(
    r: &LevelsReader<'_, S>,
    signal: usize,
    ticks: std::ops::Range<i64>,
) -> (Vec<Event>, Vec<(i64, Level)>)
where
    S::Error: std::fmt::Debug,
{
    let words = SIGNALS[signal].0.div_ceil(64) as usize;
    let (mut events, mut said) = (Vec::new(), Vec::new());
    r.steps(signal as u32, ticks, |s| {
        match s {
            LevelsStep::Level { at, level } => said.push((at, owned(level, 0, words))),
            LevelsStep::Changes { ticks, levels } => {
                for (i, t) in ticks.iter().enumerate() {
                    events.push((*t, Ok(owned(levels, i, words))));
                }
            }
            // a gap that goes on into the next chunk is said again there
            LevelsStep::Gap { from, cause, .. } => {
                if events.last().is_none_or(|e: &Event| e.1.is_ok()) {
                    events.push((from, Err(cause)));
                }
            }
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    (events, said)
}

/// `r` says of each signal what was given, read whole, from ticks in the middle, and at single ticks.
fn check<S: ww_tape::ByteSource>(r: &LevelsReader<'_, S>, given: &Given, rng: &mut Rng)
where
    S::Error: std::fmt::Debug,
{
    let end = r.known_to().unwrap();
    for (signal, want) in given.signals.iter().enumerate() {
        let (mut got, said) = steps(r, signal, 0..end + 1);
        assert_eq!(
            said,
            [],
            "signal {signal}: a level is said where none is due"
        );
        // before its first change it isn't known
        if got.first().is_some_and(|g| g.1.is_err()) {
            got.drain(..1);
        }
        assert!(got == *want, "signal {signal}");
        let words = SIGNALS[signal].0.div_ceil(64) as usize;
        for _ in 0..40 {
            let at = rng.below(end as u64) as i64;
            let to = at + 1 + rng.below(5000) as i64;
            let before = want.iter().rfind(|c| c.0 < at);
            let (mut got, said) = steps(r, signal, at..to);
            if let Some((_, Ok(level))) = before {
                assert_eq!(said, [(at, level.clone())]);
            } else {
                assert_eq!(said, []);
                assert!(got.remove(0).1.is_err());
            }
            let within = want.iter().filter(|c| c.0 >= at && c.0 < to);
            assert!(got.iter().eq(within), "signal {signal} from {at} to {to}");
            let mut level = LevelBuf::default();
            let found = r.level_at(signal as u32, at, &mut level).unwrap();
            match want.iter().rfind(|c| c.0 <= at) {
                Some((_, Ok(want))) => {
                    assert!(matches!(found, LevelAt::Level { .. }));
                    assert_eq!(owned(level.planes(), 0, words), *want);
                }
                _ => assert!(matches!(found, LevelAt::Gap { .. })),
            }
        }
    }
}

/// Each summary counts every change of its run, and what was seen: a lone level or a pulse of one tick is never lost.
fn check_summaries<S: ww_tape::ByteSource>(r: &LevelsReader<'_, S>, given: &Given)
where
    S::Error: std::fmt::Debug,
{
    let mut buf = Vec::new();
    let mut levels = BTreeSet::new();
    let mut counted = vec![0u64; SIGNALS.len()];
    for i in 0..r.summaries().len() {
        let s = r.read_summary(i, &mut buf).unwrap();
        levels.insert(s.level);
        let mut changes = 0;
        for one in s.signals() {
            let given = &given.signals[one.signal as usize];
            changes += one.changes;
            if s.level == 0 {
                counted[one.signal as usize] += one.changes;
            }
            if one.changes > 0 {
                assert!(given.iter().any(|g| g.0 == one.first && g.1.is_ok()));
                assert!(given.iter().any(|g| g.0 == one.last && g.1.is_ok()));
            }
            // every change strictly in the run is within what the summary says
            for (t, e) in given.iter().filter(|g| g.0 > s.start && g.0 < s.end) {
                match e {
                    Ok(_) => assert!((one.first..=one.last).contains(t)),
                    Err(_) => assert!(one.gap),
                }
            }
        }
        assert_eq!(changes, s.items);
        for (signal, given) in given.signals.iter().enumerate() {
            let inside = given.iter().any(|g| g.0 > s.start && g.0 < s.end);
            assert!(!inside || s.signal(signal as u32).is_some());
        }
    }
    let want: Vec<u64> = given
        .signals
        .iter()
        .map(|g| g.iter().filter(|e| e.1.is_ok()).count() as u64)
        .collect();
    assert_eq!(counted, want, "the summaries of chunks count every change");
    assert!(levels.contains(&1), "enough chunks for a level above");
}

fn tape_of(chunks: usize, close: bool, seed: u64) -> (Vec<u8>, Given) {
    let defs = defs();
    let mut r = Rng(seed);
    let mut to = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let tape = to.sink().tape();
    // checkpoints on the way, so an index lists the chunks also without a close
    to.set_index_policy(IndexPolicy {
        bytes: exact_units::Bytes::new(3000),
        interval: None,
        ..IndexPolicy::default()
    })
    .unwrap();
    let mut w = LevelsWriter::new(&defs, PINS, 0, 1 << 20).unwrap();
    let mut given = Given::new();
    for _ in 0..chunks {
        given.fill(&mut r, &mut w, 60);
        w.end_chunk(&mut to, &defs, given.at).unwrap();
    }
    if close {
        w.end_piece(&mut to, &defs).unwrap();
        to.close().unwrap();
    } else {
        drop(to);
    }
    (tape.to_vec().unwrap(), given)
}

#[test]
fn random_banks_come_back_equal_from_a_tape() {
    let (tape, given) = tape_of(3 * SUMMARY_CHUNKS + 5, true, 77);
    let r = TapeReader::open(&tape[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    let pins = pins!(&r);
    check(&pins, &given, &mut Rng(5));
    check_summaries(&pins, &given);
}

/// A crash, then the resume of the same piece with the summaries that were open: nothing written is lost.
#[test]
fn a_resumed_piece_goes_on_with_its_summaries() {
    for chunks in [
        1,
        SUMMARY_CHUNKS - 1,
        SUMMARY_CHUNKS,
        2 * SUMMARY_CHUNKS + 3,
    ] {
        for closed in [false, true] {
            let (tape, mut given) = tape_of(chunks, closed, 9 + chunks as u64);
            let defs = defs();
            let mut sink = MemSink::new();
            ww_tape::TapeSink::write_all(&mut sink, &tape).unwrap();
            let kept = sink.tape();
            let options = WriterOptions {
                sync: SyncPolicy::None,
                ..WriterOptions::default()
            };
            let (mut to, _) = TapeWriter::resume_on(sink, options).unwrap();
            let r = TapeReader::open(&tape[..]).unwrap();
            let pins = pins!(&r);
            let mut w = LevelsWriter::new(&defs, PINS, given.at, 1 << 20).unwrap();
            w.go_on(&pins, 0).unwrap();
            // the new writer knows no level
            for told in &mut given.signals {
                if told.last().is_some_and(|t| t.1.is_ok()) {
                    told.push((given.at, Err(GapCause::NOT_KNOWN)));
                }
            }
            let mut rng = Rng(3);
            for _ in 0..2 * SUMMARY_CHUNKS {
                given.fill(&mut rng, &mut w, 60);
                w.end_chunk(&mut to, &defs, given.at).unwrap();
            }
            w.end_piece(&mut to, &defs).unwrap();
            to.close().unwrap();
            let tape = kept.to_vec().unwrap();
            let r = TapeReader::open(&tape[..]).unwrap();
            assert!(r.verify(0).unwrap().holds);
            let pins = pins!(&r);
            check(&pins, &given, &mut Rng(6));
            check_summaries(&pins, &given);
        }
    }
}

/// One flipped byte in a chunk: what its other stretches say stays, and nothing said is wrong.
#[test]
fn a_flipped_byte_never_gives_a_wrong_level() {
    let (tape, given) = tape_of(4, true, 21);
    let r = TapeReader::open(&tape[..]).unwrap();
    let chunk = pins!(&r).chunks()[2].entry;
    let end = pins!(&r).known_to().unwrap();
    let whole = chunk.offset as usize..(chunk.offset + u64::from(chunk.len)) as usize;
    for at in whole.step_by(7) {
        let mut bad = tape.clone();
        bad[at] ^= 0x10;
        let r = TapeReader::open(&bad[..]).unwrap();
        assert!(!r.verify(0).is_ok_and(|v| v.holds), "byte {at} isn't seen");
        let pins = pins!(&r);
        let mut named = Vec::new();
        pins.damage(|d| {
            named.push(d.offset);
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(pins.chunks().len(), 4, "the index still lists the chunk");
        assert!(named.iter().all(|o| *o == chunk.offset), "byte {at}");
        for (signal, want) in given.signals.iter().enumerate() {
            let (got, _) = steps(&pins, signal, 0..end + 1);
            // a change is given as it was, or not at all, and every other chunk's is given
            let changes: Vec<_> = got.iter().filter(|g| g.1.is_ok()).collect();
            assert!(changes.iter().all(|g| want.contains(g)), "byte {at}");
            let outside = |t: i64| t < chunk.first_tick || t > chunk.latest_end;
            // a byte of the block's header or a CRC loses nothing, and then nothing is named
            let due = |t: i64| outside(t) || named.is_empty();
            for w in want.iter().filter(|w| w.1.is_ok() && due(w.0)) {
                assert!(
                    changes.contains(&w),
                    "byte {at}, signal {signal}, tick {}",
                    w.0
                );
            }
        }
    }
}

/// A tick and the words of the level said from there on.
type Said = (i64, Vec<u64>);

/// Ten signals so wide that a chunk's frame fills its first segment, in three chunks of one change a signal: the tape,
/// and what the first signal must say.
fn wide_tape() -> (Vec<u8>, Vec<Said>) {
    let defs = defs_of(&[(65_535, SignalLevels::Two); 10]);
    let mut to = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let tape = to.sink().tape();
    let mut w = LevelsWriter::new(&defs, PINS, 0, 1 << 20).unwrap();
    let mut r = Rng(31);
    let mut first = Vec::new();
    for chunk in 0..3 {
        for signal in 0..10 {
            let mut value: Vec<u64> = (0..1024).map(|_| r.below(u64::MAX)).collect();
            value[1023] &= (1 << 63) - 1;
            let level = Planes {
                value: &value,
                other: None,
                strength: None,
            };
            let at = chunk * 100 + 50;
            w.builder().push(signal, &[at], level).unwrap();
            if signal == 0 {
                first.push((at, value));
            }
        }
        w.end_chunk(&mut to, &defs, chunk * 100 + 100).unwrap();
    }
    w.end_piece(&mut to, &defs).unwrap();
    to.close().unwrap();
    (tape.to_vec().unwrap(), first)
}

/// What signal 0 says: its changes and its gaps.
fn first_signal(tape: &[u8]) -> (Vec<Said>, Vec<(i64, i64, GapCause)>) {
    let r = TapeReader::open(tape).unwrap();
    let (mut changes, mut gaps) = (Vec::new(), Vec::new());
    let pins = pins!(&r);
    pins.steps(0, 0..300, |s| {
        match s {
            LevelsStep::Changes { ticks, levels } => {
                changes.extend(ticks.iter().copied().zip([levels.value.to_vec()]));
            }
            LevelsStep::Gap { from, to, cause } => gaps.push((from, to, cause)),
            LevelsStep::Level { .. } => unreachable!("no gap ends at a chunk's start here"),
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    (changes, gaps)
}

/// The levels at a chunk's start are damaged: the chunk before says them, only where that is whole; the damage is
/// named all the same.
#[test]
fn a_damaged_frame_is_made_up_from_a_whole_chunk_before() {
    let (mut tape, want) = wide_tape();
    let not_yet = (0, 100, GapCause::NOT_KNOWN);
    assert_eq!(first_signal(&tape), (want.clone(), vec![not_yet]));

    let payload = |tape: &[u8], chunk: usize| {
        let r = TapeReader::open(tape).unwrap();
        let e = pins!(&r).chunks()[chunk].entry;
        let block = &tape[e.offset as usize..][..e.len as usize];
        let c = Block::read(block).unwrap().chunk().unwrap();
        (e.offset as usize + c.payload_offset(), c.payload().len())
    };
    let (second, _) = payload(&tape, 1);
    let (first, first_len) = payload(&tape, 0);
    tape[second + 100] ^= 1;
    assert_eq!(first_signal(&tape), (want.clone(), vec![not_yet]));
    let r = TapeReader::open(&tape[..]).unwrap();
    assert!(!r.verify(0).is_ok_and(|v| v.holds));
    let pins = pins!(&r);
    let mut named = Vec::new();
    pins.damage(|d| {
        named.push((d.chunk, d.what));
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(named, [(1, LevelsLost::Frame)]);
    let mut level = LevelBuf::default();
    let at = pins.level_at(0, 120, &mut level).unwrap();
    assert_eq!(at, LevelAt::Level { since: None });
    assert_eq!(level.planes().value, want[0].1);

    // the changes of another signal in the chunk before are damaged too: that chunk isn't whole
    tape[first + first_len - 10] ^= 1;
    let lost = (100, 200, GapCause::LOST);
    assert_eq!(first_signal(&tape), (want, vec![not_yet, lost]));
    let r = TapeReader::open(&tape[..]).unwrap();
    let at = pins!(&r).level_at(0, 120, &mut level).unwrap();
    let cause = GapCause::LOST;
    assert_eq!(at, LevelAt::Gap { from: 100, cause });
}

/// The bytes of a small tape with every kind of signal, gaps and a summary: a change of them is a format change.
#[test]
fn golden_levels() {
    let defs = defs();
    let mut to = crate::reopened::begin();
    let mut w = LevelsWriter::new(&defs, PINS, 0, 1 << 20).unwrap();
    let (mut given, mut rng) = (Given::new(), Rng(21));
    for _ in 0..2 {
        given.fill(&mut rng, &mut w, 60);
        w.end_chunk(&mut to, &defs, given.at).unwrap();
    }
    w.end_piece(&mut to, &defs).unwrap();
    let tape = crate::reclose::close(to);
    crate::reclose::golden(&tape, "levels");
    let r = TapeReader::open(&tape[..]).unwrap();
    check(&pins!(&r), &given, &mut Rng(1));
}

/// Over the pieces of a chain a writer keeps the levels it knows, and each piece's summaries cover its own chunks.
#[test]
fn a_chain_goes_on_with_its_levels_after_a_cut() {
    let defs = defs();
    let mem = MemPieces::new();
    let options = ChainOptions {
        writer: WriterOptions {
            sync: SyncPolicy::None,
            ..WriterOptions::default()
        },
        ..ChainOptions::default()
    };
    let mut chain = PieceChain::create_on(mem.clone(), crate::mux::OWNER, 0, &[], options).unwrap();
    let mut w = LevelsWriter::new(&defs, PINS, 0, 1 << 20).unwrap();
    let (mut given, mut rng) = (Given::new(), Rng(31));
    for piece in 0..3 {
        if piece > 0 {
            w.end_piece(chain.writer().unwrap(), &defs).unwrap();
            chain.cut_now(&defs).unwrap();
        }
        for _ in 0..2 * SUMMARY_CHUNKS + 2 {
            given.fill(&mut rng, &mut w, 40);
            w.end_chunk(chain.writer().unwrap(), &defs, given.at)
                .unwrap();
        }
    }
    w.end_piece(chain.writer().unwrap(), &defs).unwrap();
    chain.close().unwrap();
    let tape = crate::mux::pieces(&mem).concat();
    let r = TapeReader::open(&tape[..]).unwrap();
    assert_eq!(r.pieces().len(), 3);
    for i in 0..3 {
        assert!(r.verify(i).unwrap().holds, "piece {i}");
    }
    let pins = pins!(&r);
    check(&pins, &given, &mut Rng(8));
    check_summaries(&pins, &given);
}

/// In a run long enough for every level of summaries, a wire is X once and another pulses for one tick: each summary
/// above them shows both.
#[test]
fn a_lone_x_and_a_pulse_of_one_tick_show_in_every_summary() {
    // two summaries of 4,096 chunks, which the one of the highest level joins
    const CHUNKS: i64 = 2 * 16 * 16 * 16;
    const LEVELS: std::ops::RangeInclusive<u8> = 0..=3;
    let bank = [
        (1, SignalLevels::Two),
        (8, SignalLevels::Four),
        (1, SignalLevels::Two),
    ];
    let defs = defs_of(&bank);
    let mut to = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let tape = to.sink().tape();
    let mut w = LevelsWriter::new(&defs, PINS, 0, 1 << 20).unwrap();
    // the pulse and the X in one chunk in the middle; signal 0 changes in every chunk
    let at = 1234 * 10 + 5;
    for c in 0..CHUNKS {
        let start = c * 10;
        let b = w.builder();
        if c == 0 {
            b.push(1, &[0], Planes::of_value(&[0x5a])).unwrap();
            b.push(2, &[0], Planes::of_value(&[0])).unwrap();
        }
        b.push(0, &[start], Planes::of_value(&[c as u64 & 1]))
            .unwrap();
        if start + 5 == at {
            let x = Planes {
                other: Some(&[1, 0]),
                ..Planes::of_value(&[0x5b, 0x5a])
            };
            b.push(1, &[at, at + 1], x).unwrap();
            b.push(2, &[at, at + 1], Planes::of_value(&[1, 0])).unwrap();
        }
        w.end_chunk(&mut to, &defs, start + 10).unwrap();
    }
    w.end_piece(&mut to, &defs).unwrap();
    to.close().unwrap();
    let tape = tape.to_vec().unwrap();
    let r = TapeReader::open(&tape[..]).unwrap();
    let pins = pins!(&r);
    let mut buf = Vec::new();
    let mut found = BTreeSet::new();
    for i in 0..pins.summaries().len() {
        let s = pins.read_summary(i, &mut buf).unwrap();
        if !(s.start..s.end).contains(&at) {
            continue;
        }
        assert!(found.insert(s.level), "one summary of a level covers it");
        let (x, pulse) = (s.signal(1).unwrap(), s.signal(2).unwrap());
        // the first level of a signal is a change too, in the run that holds it
        let first = u64::from(s.start == 0);
        assert_eq!(
            (x.changes, x.last),
            (2 + first, at + 1),
            "level {}",
            s.level
        );
        assert_eq!((pulse.changes, pulse.last), (2 + first, at + 1));
        if first == 0 {
            assert_eq!((x.first, pulse.first), (at, at));
        }
        assert_eq!(x.seen.bits() & 0b1000, 0b1000, "X in level {}", s.level);
        assert_eq!(pulse.seen.bits(), 0b11);
    }
    assert_eq!(found, LEVELS.collect());
}

/// A follower gives the chunks of a levels track in order, each read with the bank's shape.
#[test]
fn a_follower_gives_the_chunks_of_a_levels_track() {
    use ww_tape_fs::follow::{ChainFollower, FollowOptions, TrackItem};
    let (tape, _) = tape_of(5, true, 41);
    let path = crate::pieces::scratch("follow-levels").join("levels.wwt");
    std::fs::write(&path, &tape).unwrap();
    let options = FollowOptions {
        tapes: ww_tape::PieceTapes::One,
        ..FollowOptions::default()
    };
    let (id, _) = defs().track_identity(PINS).unwrap();
    let shape = ww_tape::levels::bank_of(&defs(), PINS).unwrap();
    let mut follower = ChainFollower::new(&path, options).unwrap().track(id);
    let r = TapeReader::open(&tape[..]).unwrap();
    let mut entries = pins!(&r).chunks().to_vec().into_iter();
    while let Some(item) = follower.wait_next().unwrap() {
        let TrackItem::Levels(block) = item else {
            panic!("not a levels chunk: {item:?}")
        };
        let e = entries.next().unwrap().entry;
        assert_eq!((block.first, block.start), (e.first_item, e.first_tick));
        assert_eq!((block.count, block.end), (e.count as u32, e.latest_end));
        assert!(block.chunk(&shape).unwrap().is_whole());
    }
    assert_eq!(entries.count(), 0);
}

/// A definition whose bank breaks a rule is refused where it is defined.
#[test]
fn a_bank_that_breaks_a_rule_is_refused() {
    const NONE: LevelsDef<'static> = LevelsDef {
        signals: RefVec::Slice { slice: &[] },
        scopes: RefVec::Slice { slice: &[] },
        names: RefVec::Slice { slice: &[] },
        value_names: RefVec::Slice { slice: &[] },
        early: 0,
    };
    fn refused(bank: LevelsDef<'_>) -> BankError {
        with_def(&[], |t| {
            let kind = TrackKind::Levels(bank);
            let mut defs = base_defs().clone();
            match hold(&mut defs, &[Describe::Track(TrackDef { kind, ..t })]) {
                Err(DescribeError::Levels { error, .. }) => error,
                other => panic!("{other:?}"),
            }
        })
    }
    let one = [signal((8, SignalLevels::Two))];
    let signals = RefVec::Slice { slice: &one };
    let scope = |parent| ScopeDef {
        parent: UNib32(parent),
        name: "top",
        kind: "module",
    };
    let name = |signal, scope| SignalName {
        signal: UNib32(signal),
        scope: UNib32(scope),
        name: "a",
        range: None,
    };
    let none = refused(NONE);
    assert_eq!(none, BankError::Signals);
    let wide = [signal((65_536, SignalLevels::Two))];
    let wide = refused(LevelsDef {
        signals: RefVec::Slice { slice: &wide },
        ..NONE
    });
    assert_eq!(wide, BankError::Width { signal: 0 });
    let narrow = [
        signal((1, SignalLevels::Two)),
        signal((0, SignalLevels::Two)),
    ];
    let narrow = refused(LevelsDef {
        signals: RefVec::Slice { slice: &narrow },
        ..NONE
    });
    assert_eq!(narrow, BankError::Width { signal: 1 });
    let many = [(); 257].map(|()| signal((65_535, SignalLevels::Two)));
    let many = refused(LevelsDef {
        signals: RefVec::Slice { slice: &many },
        ..NONE
    });
    assert_eq!(many, BankError::Wires);
    // a scope around itself, which a reader would follow without end
    let around = [scope(0), scope(2)];
    let around = refused(LevelsDef {
        signals: signals.clone(),
        scopes: RefVec::Slice { slice: &around },
        ..NONE
    });
    assert_eq!(around, BankError::Reference { at: 1 });
    for name in [name(1, 0), name(0, 1)] {
        let names = [name];
        let no_part = refused(LevelsDef {
            signals: signals.clone(),
            names: RefVec::Slice { slice: &names },
            ..NONE
        });
        assert_eq!(no_part, BankError::Reference { at: 0 });
    }
}

/// A chunk is of its bank: read with the shape of another, it is refused, never misread.
#[test]
fn a_chunk_of_another_bank_is_refused() {
    let (tape, _) = tape_of(1, true, 51);
    let r = TapeReader::open(&tape[..]).unwrap();
    let pins = pins!(&r);
    let mut buf = Vec::new();
    let b = r.read_block(0, &pins.chunks()[0].entry, &mut buf).unwrap();
    let mut other = SIGNALS;
    other[3].0 = 9;
    for (bank, reads) in [(SIGNALS, true), (other, false)] {
        let shape = ww_tape::levels::bank_of(&defs_of(&bank), PINS).unwrap();
        let read = ww_tape::levels::LevelsChunk::read(b.chunk().unwrap(), &shape);
        assert_eq!(read.is_ok(), reads);
    }
}

/// The example of the book: a bus of eight wires and its strobe.
#[test]
fn a_bus_and_its_strobe() {
    let mut defs = base_defs().clone();
    let Describe::Track(any) = track(PINS.get(), CLOCK) else {
        unreachable!("track() gives a track")
    };
    // --8<-- [start:define]
    let signal = |width, levels| SignalDef {
        width: UNib32(width),
        levels,
        type_name: "",
        value_names: UNib32(0),
    };
    let signals = [signal(1, SignalLevels::Two), signal(8, SignalLevels::Four)];
    let name = |signal, name| SignalName {
        signal: UNib32(signal),
        scope: UNib32(0),
        name,
        range: None,
    };
    let names = [name(0, "strobe"), name(1, "data")];
    let bank = TrackKind::Levels(LevelsDef {
        signals: RefVec::Slice { slice: &signals },
        names: RefVec::Slice { slice: &names },
        scopes: RefVec::Slice { slice: &[] },
        value_names: RefVec::Slice { slice: &[] },
        early: 0,
    });
    // --8<-- [end:define]
    let of_bank = TrackDef {
        items: Items::RawBytes,
        kind: bank,
        ..any
    };
    hold(&mut defs, &[Describe::Track(of_bank)]).unwrap();
    let mut tape = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    let bytes = tape.sink().tape();
    let write = |tape: &mut TapeWriter<MemSink>| -> Result<(), Box<dyn std::error::Error>> {
        // --8<-- [start:write]
        let mut pins = LevelsWriter::new(&defs, PINS, 0, LEVELS_CHANGES_DEFAULT)?;
        // the strobe rises at tick 120 and falls at 125; the data is 0x3f from tick 100 on
        pins.builder()
            .push(0, &[0, 120, 125], Planes::of_value(&[0, 1, 0]))?;
        pins.builder()
            .push(1, &[0, 100], Planes::of_value(&[0x00, 0x3f]))?;
        pins.end_chunk(tape, &defs, 1000)?;
        pins.end_piece(tape, &defs)?;
        // --8<-- [end:write]
        Ok(())
    };
    write(&mut tape).unwrap();
    tape.close().unwrap();
    let bytes = bytes.to_vec().unwrap();
    let reader = TapeReader::open(&bytes[..]).unwrap();
    let (track_id, _) = defs.track_identity(PINS).unwrap();
    let owner = OwnerId::NONE;
    let read = || -> Result<_, Box<dyn std::error::Error>> {
        // --8<-- [start:read]
        let pins = LevelsReader::open(&reader, track_id, owner)?;
        let mut data = LevelBuf::default();
        pins.level_at(1, 122, &mut data)?;
        let mut edges = Vec::new();
        pins.steps(0, 100..200, |step| {
            if let LevelsStep::Changes { ticks, .. } = step {
                edges.extend_from_slice(ticks);
            }
            ControlFlow::Continue(())
        })?;
        // --8<-- [end:read]
        Ok((data, edges))
    };
    let (data, edges) = read().unwrap();
    assert_eq!(data.planes().value, [0x3f]);
    assert_eq!(edges, [120, 125]);
}
