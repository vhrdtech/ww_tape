//! Clocks that count places in an order, for items that have no time (TRACK-18): a table of number and text columns
//! written, cut, resumed, appended to and followed as tracks of any clock are; the rate no such clock has; the maps
//! and rates refused by a writer and by a reader.

use std::ops::Range;

use shrink_wrap::prelude::*;
use ww_tape::chunk::ChunkHead;
use ww_tape::samples::{Samples, encode, max_encoded_len};
use ww_tape::{
    BlockId, BlockKind, BlockWriter, ChainOptions, ClockDef, ClockKey, ClockMap, ClockNum,
    ClockOrigin, ClockSpec, ClockTime, Codec, ColumnKind, ColumnSpec, CutPolicy, Definitions,
    Describe, DescribeError, DescribeOwned, EndMode, EventsDef, FileBlocks, FullVersion, GridDef,
    ItemNum, Items, Magnitude, MapSegment, MemPieces, OwnerId, PieceChain, PieceStore, PieceTapes,
    Ratio64, SampleShape, Segment, SeriesGrid, SeriesValue, SessionTag, SyncPolicy, TapeReader,
    TileCoords, TrackHash, TrackKind, TrackNum, TrackRepeat, TrackSpec, TypeRef, Version,
    WireVersion, WriterOptions, clock_key, track_key,
};
use ww_tape_fs::follow::{ChainFollower, FollowError, FollowOptions, TrackItem};
use ww_tape_mux::{MuxError, MuxOptions, TapeMux};

const OWNER: OwnerId = OwnerId([0x0d; 32]);

/// The clock that counts the table's rows.
pub(crate) fn rows() -> ClockSpec<'static> {
    ClockSpec::order(clock_key(0x0d, &[], 0), "rows")
}

/// A clock of `origin` at 1 ns, of key `key`.
fn time_clock(key: u64, origin: ClockOrigin) -> ClockSpec<'static> {
    ClockSpec {
        key: ClockKey::new(key),
        rate: Magnitude::pow10(9).into(),
        resolution: Magnitude::pow10(-9).into(),
        origin,
        label: "time",
        owner: [0; 32],
    }
}

/// A column of the table on `clock`: a series of `period` rows a sample, or text with None.
pub(crate) fn column(
    clock: ClockNum,
    name: &'static str,
    period: Option<Ratio64>,
) -> TrackSpec<'static> {
    TrackSpec {
        key: track_key(0x0d, &[Segment::Name(name)]),
        clock,
        dimensions: RefVec::Slice { slice: &[] },
        items: if period.is_some() {
            Items::numbers::<i32>(None)
        } else {
            Items::RawBytes
        },
        label: name,
        repeat: TrackRepeat::Stream,
        kind: match period {
            Some(p) => TrackKind::Series(GridDef::of::<i32>(1, p)),
            None => TrackKind::Events(EventsDef::INSTANTS),
        },
        relations: RefVec::Slice { slice: &[] },
        owner: [0; 32],
        defined_twice: false,
    }
}

/// The table's clock and its columns: a number in every row, a number every fourth row, a text in every row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Table {
    clock: ClockNum,
    volts: TrackNum,
    fourth: TrackNum,
    note: TrackNum,
}

const EVERY_FOURTH: u64 = 4;

fn period(rows: u64) -> Ratio64 {
    Ratio64::int(rows).unwrap()
}

fn define(defs: &mut Definitions) -> Table {
    let clock = defs.define_clock(rows()).unwrap();
    let mut track = |name, period| defs.define_track(column(clock, name, period)).unwrap();
    Table {
        clock,
        volts: track("volts", Some(period(1))),
        fourth: track("fourth", Some(period(EVERY_FOURTH))),
        note: track("note", None),
    }
}

/// The number in row `row`.
fn volts(row: u64) -> i32 {
    row as i32 * 25 - 1000
}

/// Write rows `at` of `table`, their numbers in a chunk a column and their texts in a records block. `at` starts and
/// ends at a multiple of [EVERY_FOURTH].
fn write<T: PieceStore>(c: &mut PieceChain<T>, defs: &Definitions, table: Table, at: Range<u64>)
where
    T::Error: std::fmt::Debug,
{
    for (track, name, step) in [
        (table.volts, "volts", 1),
        (table.fourth, "fourth", EVERY_FOURTH),
    ] {
        let samples: Vec<i32> = at.clone().step_by(step as usize).map(volts).collect();
        let shape = SampleShape::new(i32::ELEMENT, 1);
        let mut bytes = vec![0u8; max_encoded_len(Codec::DELTA, shape, samples.len()).unwrap()];
        let len = encode(Codec::DELTA, shape, &samples, &mut bytes).unwrap();
        let grid = SeriesGrid::start(0, 0, Magnitude::ONE);
        let first = ItemNum::new(at.start / step);
        let count = samples.len() as u32;
        let (first_tick, last_tick) = grid.chunk_ticks(period(step), first, count).unwrap();
        let head = ChunkHead {
            kind: BlockKind::Series,
            track_id: track_key(0x0d, &[Segment::Name(name)]).id(),
            track_number: track,
            first_item: first,
            count,
            first_tick,
            last_tick,
            latest_end: last_tick,
            time_mode: 0,
            end_mode: EndMode::Absent,
            grid: Some(grid),
            tile: TileCoords::NONE,
            level: 0,
        };
        let spec = ColumnSpec {
            kind: ColumnKind::Samples,
            codec: Codec::DELTA,
            param: 0,
            len,
        };
        c.write_chunk(defs, &head, &[(spec, &bytes[..len])])
            .unwrap();
    }
    let mut buf = vec![0u8; 4096];
    let id = c.writer().unwrap().next_id();
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id, &[table.clock]).unwrap();
    for row in at {
        let text = format!("row {row}");
        let at = ClockTime::new(table.clock, row as i64);
        b.push(table.note, at, &[text.as_bytes()]).unwrap();
    }
    let len = b.finish();
    c.write_block(defs, &buf[..len]).unwrap();
}

/// What the pieces of a table hold: each number column's samples with their rows, and the texts with theirs.
#[derive(Debug, Default, PartialEq, Eq)]
struct Cells {
    volts: Vec<(i64, i32)>,
    fourth: Vec<(i64, i32)>,
    note: Vec<(i64, String)>,
}

impl Cells {
    /// The cells of rows `0..n`.
    fn of(n: u64) -> Self {
        let numbers = |step: u64| {
            (0..n)
                .step_by(step as usize)
                .map(|r| (r as i64, volts(r)))
                .collect()
        };
        Self {
            volts: numbers(1),
            fourth: numbers(EVERY_FOURTH),
            note: (0..n).map(|r| (r as i64, format!("row {r}"))).collect(),
        }
    }

    /// Add what the tape `bytes` holds of `table`.
    fn read(&mut self, bytes: &[u8], table: Table) {
        let mut blocks = FileBlocks::new(bytes);
        while let Some(b) = blocks.next_block() {
            let b = b.unwrap();
            if let Some(c) = b.chunk() {
                let head = c.head();
                let (out, step) = if head.track_number == table.volts {
                    (&mut self.volts, 1)
                } else {
                    (&mut self.fourth, EVERY_FOURTH)
                };
                let n = head.count as usize;
                let col = c.find(ColumnKind::Samples, 0).unwrap();
                let mut samples = vec![0i32; n];
                Samples::of(&col, SampleShape::new(i32::ELEMENT, 1), n)
                    .unwrap()
                    .decode(0, &mut samples)
                    .unwrap();
                let grid = SeriesGrid::of_chunk(&head, period(step)).unwrap();
                for (item, v) in (head.first_item.get()..).zip(samples) {
                    let row = grid.tick(period(step), ItemNum::new(item)).unwrap();
                    out.push((row, v));
                }
            } else if b.kind == BlockKind::Records && !b.is_repeat() {
                for r in b.records().map(Result::unwrap) {
                    if let Some(at) = r.at {
                        assert_eq!(at.clock, table.clock);
                        let text = String::from_utf8(r.item.to_vec()).unwrap();
                        self.note.push((at.ticks, text));
                    }
                }
            }
        }
    }
}

pub(crate) fn options(tapes: PieceTapes) -> ChainOptions {
    ChainOptions {
        tapes,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            producer: "order".to_owned(),
            clock: ww_tape::ClockRef::NONE,
            ..WriterOptions::default()
        },
        cut: CutPolicy::default(),
    }
}

/// The bytes of the tapes in `mem`, by key.
pub(crate) fn tapes(mem: &MemPieces) -> Vec<Vec<u8>> {
    (0..)
        .map_while(|k| mem.get(&k).unwrap())
        .map(|t| t.to_vec().unwrap())
        .collect()
}

/// The clock definition piece `i` of `bytes` holds alone.
fn clock_of(bytes: &[u8], i: usize, table: Table) -> ClockDefFacts {
    let r = TapeReader::open(bytes).unwrap();
    assert!(r.verify(i).unwrap().holds, "piece {i}");
    let at = r.definitions_at(i, u64::MAX).unwrap();
    assert!(at.is_whole(), "piece {i}: {:?}", at.lost);
    assert_eq!(at.clock_number(rows().key, [0; 32]), Some(table.clock));
    let mut defs = Definitions::new();
    defs.take_items(at.items().iter().map(Vec::as_slice))
        .unwrap();
    let items = at.items();
    let clock = items
        .iter()
        .find_map(|item| match Describe::from_ww_bytes(item).unwrap() {
            Describe::Clock(c) => Some(facts(&c)),
            _ => None,
        });
    clock.expect("the piece holds the clock")
}

/// What a reader learns of a clock's time.
#[derive(Debug, PartialEq)]
struct ClockDefFacts {
    origin: ClockOrigin,
    has_rate: bool,
    has_resolution: bool,
}

fn facts(c: &ClockDef<'_>) -> ClockDefFacts {
    ClockDefFacts {
        origin: c.origin,
        has_rate: c.time_rate().is_some(),
        has_resolution: c.time_resolution().is_some(),
    }
}

const NO_TIME: ClockDefFacts = ClockDefFacts {
    origin: ClockOrigin::Order,
    has_rate: false,
    has_resolution: false,
};

/// Each track's running hash at the newest close of the chain's last piece.
fn hashes(bytes: &[u8]) -> Vec<(TrackNum, TrackHash)> {
    let r = TapeReader::open(bytes).unwrap();
    let last = r.pieces().last().unwrap();
    let (_, rows) = last.close.as_ref().unwrap();
    rows.iter().map(|t| (t.track_number, t.hash)).collect()
}

/// A clock of origin Order gives no rate and no resolution, borrowed and owned; one of every other known origin gives
/// both, and one of an origin a newer ww_tape added gives neither.
#[test]
fn only_a_clock_that_counts_time_has_a_rate() {
    let number = ClockNum::new(1);
    let order = rows().numbered(number);
    assert_eq!(facts(&order), NO_TIME);
    for (origin, time) in [
        (ClockOrigin::Free, true),
        (ClockOrigin::Boot, true),
        (ClockOrigin::UnixEpoch, true),
        (ClockOrigin::MediaStart, true),
        (ClockOrigin::SessionStart, true),
        (ClockOrigin::Epoch, true),
        (ClockOrigin::Unknown(9), false),
    ] {
        assert_eq!(origin.counts_time(), time, "{origin:?}");
        assert!(!origin.is_order());
        let c = time_clock(1, origin).numbered(number);
        assert_eq!(c.time_rate(), time.then_some(c.rate), "{origin:?}");
        assert_eq!(
            c.time_resolution(),
            time.then_some(c.resolution),
            "{origin:?}"
        );
    }
    for spec in [rows(), time_clock(1, ClockOrigin::Boot)] {
        let c = spec.numbered(number);
        let bytes = ww_tape::open::encode(&Describe::Clock(c.clone())).unwrap();
        let DescribeOwned::Clock(owned) = DescribeOwned::from_ww_bytes_owned(&bytes).unwrap()
        else {
            panic!("a clock decodes as one");
        };
        assert_eq!(owned.time_rate(), c.time_rate());
        assert_eq!(owned.time_resolution(), c.time_resolution());
    }
}

/// A table through a cut and a resume after a close and after a crash: every cell reads back in its row, each piece
/// says alone that the clock has no rate, and the track hashes are those of a table written without a stop.
#[test]
fn a_table_reads_back_through_cuts_and_resumes() {
    let whole = MemPieces::new();
    let mut c =
        PieceChain::create_on(whole.clone(), OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    let mut defs = Definitions::new();
    let table = define(&mut defs);
    for from in [0, 40, 80] {
        write(&mut c, &defs, table, from..from + 40);
    }
    c.close().unwrap();
    let want = hashes(&tapes(&whole)[0]);
    assert_eq!(want.len(), 3, "a hash per column");

    for closed in [true, false] {
        let mem = MemPieces::new();
        let mut c =
            PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
        let mut defs = Definitions::new();
        assert_eq!(define(&mut defs), table);
        write(&mut c, &defs, table, 0..40);
        c.cut_now(&defs).unwrap();
        write(&mut c, &defs, table, 40..80);
        if closed {
            c.close().unwrap();
        } else {
            drop(c);
        }
        let (mut c, resumed) =
            PieceChain::resume_on(mem.clone(), OWNER, 0, options(PieceTapes::Each)).unwrap();
        assert_eq!(resumed.numbers_unread, 0);
        let mut defs = Definitions::with_numbers(resumed.numbers);
        assert_eq!(define(&mut defs), table, "closed: {closed}");
        assert_eq!(c.next_item(&defs, table.volts), Some(ItemNum::new(80)));
        write(&mut c, &defs, table, 80..120);
        c.close().unwrap();

        let tapes = tapes(&mem);
        assert!(tapes.len() >= 2, "closed: {closed}");
        let mut cells = Cells::default();
        for bytes in &tapes {
            assert_eq!(clock_of(bytes, 0, table), NO_TIME, "closed: {closed}");
            cells.read(bytes, table);
        }
        assert_eq!(cells, Cells::of(120), "closed: {closed}");
        assert_eq!(hashes(tapes.last().unwrap()), want, "closed: {closed}");
    }
}

/// Rows appended to a closed tape of one file: the bytes before the append stay, each cell reads back, and with the
/// append torn the old close holds the rows before it.
#[test]
fn rows_append_after_a_close() {
    let mem = MemPieces::new();
    let one = || options(PieceTapes::One);
    let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], one()).unwrap();
    let mut defs = Definitions::new();
    let table = define(&mut defs);
    write(&mut c, &defs, table, 0..40);
    c.close().unwrap();
    let before = tapes(&mem).remove(0);
    let (mut c, resumed) = PieceChain::resume_on(mem.clone(), OWNER, 0, one()).unwrap();
    let mut defs = Definitions::with_numbers(resumed.numbers);
    assert_eq!(define(&mut defs), table);
    write(&mut c, &defs, table, 40..80);
    c.close().unwrap();
    let after = tapes(&mem).remove(0);
    assert_eq!(after[..before.len()], before[..]);
    for (bytes, n) in [(&before[..], 40), (&after[..], 80)] {
        let mut cells = Cells::default();
        cells.read(bytes, table);
        assert_eq!(cells, Cells::of(n));
        let last = TapeReader::open(bytes).unwrap().pieces().len() - 1;
        assert_eq!(clock_of(bytes, last, table), NO_TIME);
    }
    let torn = &after[..after.len() - 10];
    let r = TapeReader::open(torn).unwrap();
    let id = track_key(0x0d, &[Segment::Name("volts")]).id();
    let first = r.track_entries(0, id).unwrap()[0];
    assert_eq!((first.first_tick, first.last_tick), (0, 39), "rows 0 to 39");
}

/// With the block of the order clock's first definition damaged, a reader finds the definition in its copy, still
/// without a rate.
#[test]
fn a_damaged_first_definition_reads_from_its_copy() {
    let mem = MemPieces::new();
    let mut c =
        PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    let mut defs = Definitions::new();
    let table = define(&mut defs);
    for k in 0..40 {
        write(&mut c, &defs, table, k * 40..(k + 1) * 40);
    }
    c.close().unwrap();
    let mut bytes = tapes(&mem).remove(0);
    let first = {
        let mut blocks = FileBlocks::new(&bytes[..]);
        let mut at = 0;
        loop {
            let b = blocks.next_block().unwrap().unwrap();
            let holds_clock = b.records().flatten().any(|r| {
                r.at.is_none() && matches!(Describe::from_ww_bytes(r.item), Ok(Describe::Clock(_)))
            });
            if holds_clock {
                break at + b.len() / 2;
            }
            at += b.len();
        }
    };
    bytes[first] ^= 0xff;
    let r = TapeReader::open(&bytes[..]).unwrap();
    let at = r.definitions_at(0, u64::MAX).unwrap();
    let clocks: Vec<_> = at
        .items()
        .iter()
        .filter_map(|item| match Describe::from_ww_bytes(item).unwrap() {
            Describe::Clock(c) => Some(facts(&c)),
            _ => None,
        })
        .collect();
    assert_eq!(clocks, [NO_TIME]);
}

/// A follower hands out a table's rows as they are written, their ticks the rows.
#[test]
fn a_follower_reads_the_rows() {
    let dir = crate::pieces::scratch("order-follow");
    let mut c = ww_tape_fs::chain::create(&dir, OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    let mut defs = Definitions::new();
    let table = define(&mut defs);
    write(&mut c, &defs, table, 0..40);
    c.cut_now(&defs).unwrap();
    write(&mut c, &defs, table, 40..80);
    c.close().unwrap();
    let follow = |name| {
        ChainFollower::new(&dir, FollowOptions::default())
            .unwrap()
            .track(track_key(0x0d, &[Segment::Name(name)]).id())
    };
    let mut fourth = follow("fourth");
    let mut got = vec![];
    while let Some(item) = fourth.try_next().unwrap() {
        let TrackItem::Samples(s) = item else {
            panic!("a number column gives samples: {item:?}");
        };
        for (i, v) in (s.first.get()..).zip(s.decode::<i32>().unwrap()) {
            let row = s.grid.tick(period(EVERY_FOURTH), ItemNum::new(i)).unwrap();
            got.push((row, v));
        }
    }
    assert_eq!(got, Cells::of(80).fourth);
    assert!(fourth.chain().definitions().has_clock(table.clock));
}

/// A map from `from` to `to`, an epoch link where `link`, else a fitted one.
fn map(from: ClockNum, to: ClockNum, link: bool) -> Describe<'static> {
    static LINK: [MapSegment; 1] = [MapSegment::offset(0, 5)];
    static FITTED: [MapSegment; 1] = [MapSegment {
        error: 3,
        ..MapSegment::offset(0, 5)
    }];
    Describe::Map(ClockMap {
        from,
        to,
        segments: RefVec::Slice {
            slice: if link { &LINK } else { &FITTED },
        },
    })
}

/// A track of map segments on `clock`: how a producer writes a map it estimates as it runs.
fn map_track(clock: ClockNum, krate: &'static str) -> TrackSpec<'static> {
    TrackSpec {
        items: Items::ShrinkWrap(TypeRef {
            bundle: RefVec::Slice { slice: &[] },
            krate: FullVersion::new(krate, Version::new(0, 33, 0)),
            path: "describe::MapSegment",
            wire: Some(WireVersion::new(2, 1)),
        }),
        ..column(clock, "drift", None)
    }
}

/// An order clock of any other rate or resolution is refused with its number, through the definitions and a mux.
#[test]
fn an_order_clock_with_a_rate_is_refused() {
    let nanos = time_clock(1, ClockOrigin::Order);
    let bad = [
        nanos.clone(),
        ClockSpec {
            rate: nanos.rate,
            ..rows()
        },
        ClockSpec {
            resolution: Magnitude::pow10(3).into(),
            ..rows()
        },
    ];
    let mem = MemPieces::new();
    let mux = TapeMux::create(
        mem,
        OWNER,
        0,
        &[],
        options(PieceTapes::Each),
        MuxOptions::default(),
    )
    .unwrap();
    let clock = ClockNum::new(1);
    for spec in bad {
        let mut defs = Definitions::new();
        assert_eq!(
            defs.define_clock(spec.clone()),
            Err(DescribeError::OrderRate { clock })
        );
        assert!(defs.is_empty());
        match mux.define_clock(spec) {
            Err(MuxError::Describe(e)) => assert_eq!(e, DescribeError::OrderRate { clock }),
            other => panic!("the definitions refuse it: {other:?}"),
        }
    }
    mux.define_clock(rows()).unwrap();
    mux.close().unwrap();
}

/// No map names an order clock at either end, in a batch, with the clock or over the clocks held; an epoch link and a
/// track of map segments neither. A refused batch holds nothing.
#[test]
fn an_order_clock_is_in_no_map() {
    let mut defs = Definitions::new();
    let order = defs.define_clock(rows()).unwrap();
    let other = defs
        .define_clock(ClockSpec::order(ClockKey::new(7), "other"))
        .unwrap();
    let time = defs.define_clock(time_clock(1, ClockOrigin::Boot)).unwrap();
    let held = defs.clone();
    let refused = |clock| Err(DescribeError::OrderMapped { clock });
    for link in [true, false] {
        for (from, to, named) in [
            (order, time, order),
            (time, order, order),
            (order, other, order),
        ] {
            assert_eq!(defs.define_all(&[map(from, to, link)]), refused(named));
        }
    }
    let segments = [MapSegment::offset(0, 5)];
    let next = ClockNum::new(4);
    // a new order clock with a map, and an epoch clock linked to the rows
    assert_eq!(
        defs.define_clock_with_maps(
            ClockSpec::order(ClockKey::new(8), "mapped"),
            &[(time, &segments)]
        )
        .map(drop),
        refused(next)
    );
    assert_eq!(
        defs.define_clock_with_maps(time_clock(9, ClockOrigin::Epoch), &[(order, &segments)])
            .map(drop),
        refused(order)
    );
    assert_eq!(
        defs.define_track(map_track(order, "ww_tape")).map(drop),
        refused(order)
    );
    assert_eq!(defs, held, "nothing refused is held");
    // map segments on a clock that counts time, and another crate's type of that name on the rows
    defs.define_track(map_track(time, "ww_tape")).unwrap();
    defs.define_track(map_track(order, "other_crate")).unwrap();
}

/// A held clock that counts time and is in a map, or has a track of map segments, can't be defined again as an order
/// clock; one in no map can.
#[test]
fn a_mapped_clock_does_not_become_an_order_clock() {
    let again = |key| ClockSpec::order(ClockKey::new(key), "again");
    let mut defs = Definitions::new();
    let [a, b, c, d] =
        [1, 2, 3, 4].map(|k| defs.define_clock(time_clock(k, ClockOrigin::Boot)).unwrap());
    defs.define(&map(a, b, false)).unwrap();
    let track = defs.define_track(map_track(c, "ww_tape")).unwrap();
    for (key, clock) in [(1, a), (2, b), (3, c)] {
        assert_eq!(
            defs.define_clock(again(key)),
            Err(DescribeError::OrderMapped { clock })
        );
    }
    assert_eq!(defs.define_clock(again(4)), Ok(d));
    assert_eq!(defs.define_clock(again(4)), Ok(d), "and once more");
    assert!(defs.close(track));
}

/// A block of the definitions `items`, whatever they say: what a broken writer leaves.
fn definitions_block(items: &[Describe<'_>]) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let id = BlockId::new(SessionTag::writable(1), 0);
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, id, &[]).unwrap();
    for d in items {
        let item = ww_tape::open::encode(d).unwrap();
        b.push_describe(&[&item]).unwrap();
    }
    let len = b.finish();
    buf.truncate(len);
    buf
}

/// A file whose order clock has a rate, or is in a map, is refused by a reader that holds its definitions, with the
/// clock named: from the reader's lookup and by a follower.
#[test]
fn a_reader_refuses_a_file_that_breaks_the_rules() {
    let (one, two) = (ClockNum::new(1), ClockNum::new(2));
    let order = || Describe::Clock(rows().numbered(one));
    let time = Describe::Clock(time_clock(1, ClockOrigin::Boot).numbered(two));
    let rated = Describe::Clock(time_clock(1, ClockOrigin::Order).numbered(one));
    for (name, items, want) in [
        ("rate", vec![rated], DescribeError::OrderRate { clock: one }),
        (
            "map-from",
            vec![order(), time.clone(), map(one, two, false)],
            DescribeError::OrderMapped { clock: one },
        ),
        (
            "map-to",
            vec![order(), time, map(two, one, true)],
            DescribeError::OrderMapped { clock: one },
        ),
    ] {
        let block = definitions_block(&items);
        let r = TapeReader::open(&block[..]).unwrap();
        let at = r.definitions_at(0, u64::MAX).unwrap();
        assert_eq!(at.items.len(), items.len(), "{name}");
        let taken = Definitions::new().take_items(at.items().iter().map(Vec::as_slice));
        assert_eq!(taken, Err(want.clone()), "{name}");
        // the clock itself gives no rate, whatever the file says
        for item in at.items() {
            if let Describe::Clock(c) = Describe::from_ww_bytes(&item).unwrap()
                && c.number == one
            {
                assert_eq!(facts(&c), NO_TIME, "{name}");
            }
        }

        let dir = crate::pieces::scratch(&format!("order-refused-{name}"));
        std::fs::write(dir.join(ww_tape_fs::piece_name(0)), &block).unwrap();
        let mut f = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
        match f.try_next() {
            Err(FollowError::Definitions { offset: 0, error }) => assert_eq!(error, want, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

/// The golden table, two pieces of a closed chain of one file, pinned byte for byte.
#[test]
fn order_golden() {
    let mem = MemPieces::new();
    let mut c =
        PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::One)).unwrap();
    let mut defs = Definitions::new();
    let table = define(&mut defs);
    write(&mut c, &defs, table, 0..8);
    c.cut_now(&defs).unwrap();
    write(&mut c, &defs, table, 8..16);
    c.close().unwrap();
    let bytes = tapes(&mem).remove(0);
    let pieces = TapeReader::open(&bytes[..]).unwrap().pieces().len();
    assert_eq!(pieces, 2);
    for i in 0..pieces {
        assert_eq!(clock_of(&bytes, i, table), NO_TIME);
    }
    crate::quiet::golden(&bytes, "order");
}
