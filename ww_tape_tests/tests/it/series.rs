//! A series track written and read back with ww_tape alone: its definition, its chunks' grids (a start, an
//! autorange prefix change, a gap) and its samples, from `Series<Fixed<..>>` batches to chunk columns without a float.

use ww_tape::ItemNum;

use std::path::PathBuf;
use ww_tape::TrackId;
use ww_tape::{ClockNum, RecordTrack, TrackNum};

use exact_units::prefix::{Micro, Milli};
use exact_units::units::{Ampere, Second, Tick};
use exact_units::{Fixed, MagnitudeOf, units::Per};
use shrink_wrap::prelude::*;
use shrink_wrap::series::Series;
use ww_tape::chunk::ChunkHead;
use ww_tape::samples::{Samples, encode, max_encoded_len};
use ww_tape::{
    BlockKind, ClockDef, ClockOrigin, Codec, ColumnKind, ColumnSpec, Describe, DescribeOwned,
    EndMode, FileBlocks, FullVersion, GridDef, Layout, Magnitude, Producer, Ratio64, Recovery,
    SampleShape, Segment, SeriesGrid, SeriesTimeline, SeriesValue, SyncPolicy, TapeReader,
    TapeWriter, TrackDef, TrackKind, TypeRef, Version, clock_key, track_key,
};

use crate::pieces::push_hex;

const TRACK_NUM: TrackNum = TrackNum::new(TRACK);

const CLOCK: ClockNum = ClockNum::new(1);
const TRACK: u32 = 1;
const CHANNELS: u32 = 2;
/// Samples per chunk at most.
const CHUNK_MAX: u64 = 128;
/// Samples per received batch.
const BATCH: usize = 32;
/// First tick of the series.
const START: i64 = 1_000;
/// Ticks between the last sample before the gap and the first after it.
const GAP: i64 = 5_000_000;

type MicroAmps = Fixed<Ampere, Micro, i32>;
type MilliAmps = Fixed<Ampere, Milli, i32>;

/// 48 kHz on a 1 ns clock.
fn period() -> Ratio64 {
    Ratio64::new(62_500, 3).unwrap()
}

/// Stored number of channel `c` of sample `i`.
fn value(i: u64, c: u32) -> i32 {
    ((i as i32 * 37) % 1000) - 500 + c as i32 * 10_000
}

/// Flags of sample `i`: overrange (1) for a stretch after the prefix change, a dropout (2) for a few samples after
/// the gap.
pub(crate) fn flags_of(i: u64) -> u32 {
    match i {
        400..420 => 1,
        500..503 => 2,
        _ => 0,
    }
}

/// A stretch of the recording: samples `from..to` as the device sends them.
#[derive(Copy, Clone)]
enum Unit {
    Micro,
    Milli,
}

/// Samples 0..320 in µA, 320..480 in mA (the device autoranged), 480..640 in µA after a gap.
const STRETCHES: [(u64, u64, Unit, bool); 3] = [
    (0, 320, Unit::Micro, false),
    (320, 480, Unit::Milli, false),
    (480, 640, Unit::Micro, true),
];

/// One received batch of samples `from..to`, its bytes as they came from the wire.
fn batch(from: u64, to: u64, unit: Unit) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let len = match unit {
        Unit::Micro => {
            let items: Vec<[MicroAmps; 2]> = (from..to)
                .map(|i| [MicroAmps::new(value(i, 0)), MicroAmps::new(value(i, 1))])
                .collect();
            Series::new(&items).to_ww_bytes(&mut buf).unwrap().len()
        }
        Unit::Milli => {
            let items: Vec<[MilliAmps; 2]> = (from..to)
                .map(|i| [MilliAmps::new(value(i, 0)), MilliAmps::new(value(i, 1))])
                .collect();
            Series::new(&items).to_ww_bytes(&mut buf).unwrap().len()
        }
    };
    buf.truncate(len);
    buf
}

/// A received batch decoded and put into `column` as stored numbers, channels interleaved: no float on the way.
/// Its scale is the type's.
fn ingest<V>(bytes: &[u8], column: &mut Vec<i32>) -> Magnitude
where
    V: SeriesValue<Scalar = i32> + for<'i> DeserializeShrinkWrap<'i>,
    [V; 2]: for<'i> shrink_wrap::series::SeriesColumns<'i>,
{
    let s = Series::<[V; 2]>::from_ww_bytes(bytes).unwrap();
    for item in &s {
        for v in item {
            let mut n = [0i32; 1];
            assert_eq!(v.write_parts(&mut n), 1);
            column.push(n[0]);
        }
    }
    V::SCALE
}

fn sample_type() -> TypeRef<'static> {
    TypeRef {
        bundle: RefVec::Slice { slice: &[] },
        krate: FullVersion::new("exact_units", Version::new(0, 1, 0)),
        path: "Fixed<Ampere, Micro, i32>",
        // a unit types no stored byte: no wire version needed (TRACK-14)
        wire: None,
    }
}

fn series_def() -> GridDef<'static> {
    GridDef::of::<MicroAmps>(CHANNELS, period())
}

/// The definitions of the recording.
fn definitions() -> Vec<Describe<'static>> {
    vec![
        Describe::Producer(Producer::new("series")),
        Describe::Layout(Layout::ALIGNED),
        Describe::Clock(ClockDef {
            number: CLOCK,
            key: clock_key(0x5e, &[], 1),
            rate: MagnitudeOf::<Per<Tick, Second>>::from(Magnitude::pow10(9)),
            resolution: Magnitude::pow10(-9).into(),
            origin: ClockOrigin::Boot,
            label: "dev",
        }),
        Describe::Track(TrackDef {
            number: TrackNum::new(TRACK),
            key: track_key(0x5e, &[Segment::Name("phase")]),
            clock: CLOCK,
            dimensions: RefVec::Slice { slice: &[] },
            items: ww_tape::Items::numbers::<MicroAmps>(Some(sample_type())),
            label: "phase.current",
            repeat: ww_tape::TrackRepeat::Stream,
            kind: TrackKind::Series(series_def()),
            relations: RefVec::Slice { slice: &[] },
            owner: [0; 32],
            defined_twice: false,
        }),
    ]
}

/// The id of the series track of [definitions]: what its chunks' heads carry.
pub(crate) fn series_id() -> TrackId {
    definitions()
        .iter()
        .find_map(|d| match d {
            Describe::Track(t) => Some(t.id()),
            _ => None,
        })
        .unwrap()
}

/// The definitions of [definitions] a [ww_tape::Definitions] holds, made once.
fn series_defs() -> &'static ww_tape::Definitions {
    static D: std::sync::OnceLock<ww_tape::Definitions> = std::sync::OnceLock::new();
    D.get_or_init(|| {
        let held: Vec<_> = definitions()
            .into_iter()
            .filter(|d| !matches!(d, Describe::Producer(_) | Describe::Layout(_)))
            .collect();
        let mut d = ww_tape::Definitions::new();
        crate::definitions::hold(&mut d, &held).unwrap();
        d
    })
}

/// Write the open column as chunks of at most [CHUNK_MAX] samples on `grid`.
fn complete(
    w: &mut TapeWriter<ww_tape_fs::FileSink>,
    grid: SeriesGrid,
    first: &mut u64,
    column: &mut Vec<i32>,
) {
    let shape = SampleShape::new(i32::ELEMENT, CHANNELS);
    let lanes = CHANNELS as usize;
    for part in column.chunks(CHUNK_MAX as usize * lanes) {
        let count = (part.len() / lanes) as u32;
        let (first_tick, last_tick) = grid
            .chunk_ticks(period(), ItemNum::new(*first), count)
            .unwrap();
        let mut runs = ww_tape::flag_runs::FlagRunsBuilder::new();
        for i in *first..*first + u64::from(count) {
            runs.push(1, flags_of(i)).unwrap();
        }
        let mut flags = vec![];
        runs.write(&mut flags);
        let mut bytes = vec![0u8; max_encoded_len(Codec::DELTA, shape, count as usize).unwrap()];
        let n = encode(Codec::DELTA, shape, part, &mut bytes).unwrap();
        bytes.truncate(n);
        let head = ChunkHead {
            kind: BlockKind::Series,
            track_id: series_id(),
            track_number: TrackNum::new(TRACK),
            first_item: ItemNum::new(*first),
            count,
            first_tick,
            last_tick,
            latest_end: last_tick,
            time_mode: 0,
            end_mode: EndMode::Absent,
            grid: Some(grid),
            tile: ww_tape::TileCoords::NONE,
            level: 0,
        };
        let spec = ColumnSpec {
            kind: ColumnKind::Samples,
            codec: Codec::DELTA,
            param: 0,
            len: bytes.len(),
        };
        let mut columns = vec![(spec, &bytes[..])];
        if !runs.is_empty() {
            let runs = ColumnSpec {
                kind: ColumnKind::Flags,
                codec: Codec::FLAG_RUNS,
                param: 0,
                len: flags.len(),
            };
            columns.push((runs, &flags[..]));
        }
        w.write_chunk(series_defs(), &head, &columns).unwrap();
        *first += u64::from(count);
    }
    column.clear();
}

/// The recording: batches as they come, a grid at the start, the same grid at a new scale at the prefix change and
/// a new grid after the gap.
pub(crate) fn write(path: &std::path::Path) {
    let p = period();
    let mut w = ww_tape_fs::writer::create(path, SyncPolicy::None).unwrap();
    w.set_alignment(ww_tape::ALIGNMENT).unwrap();
    let mut grid = series_def().first_grid(START);
    w.set_session(crate::id(0).session).unwrap();
    for d in definitions() {
        match d {
            Describe::Producer(p) => w.set_producer(p.name),
            Describe::Layout(l) => w.set_layout(l).unwrap(),
            _ => {}
        }
    }
    let mut next = 0u64;
    let mut column = Vec::new();
    for (from, to, unit, gap) in STRETCHES {
        for b in (from..to).step_by(BATCH) {
            let bytes = batch(b, (b + BATCH as u64).min(to), unit);
            let mut numbers = Vec::new();
            let scale = match unit {
                Unit::Micro => ingest::<MicroAmps>(&bytes, &mut numbers),
                Unit::Milli => ingest::<MilliAmps>(&bytes, &mut numbers),
            };
            let at = next + column.len() as u64 / u64::from(CHANNELS);
            let new = if gap && b == from {
                let last = grid.tick(p, ItemNum::new(at - 1)).unwrap();
                Some(SeriesGrid::start(at, last + GAP, scale))
            } else if scale != grid.scale {
                Some(grid.rescaled(scale))
            } else {
                None
            };
            if let Some(g) = new {
                complete(&mut w, grid, &mut next, &mut column);
                grid = g;
            }
            column.extend(numbers);
            if column.len() as u64 >= CHUNK_MAX * u64::from(CHANNELS) {
                complete(&mut w, grid, &mut next, &mut column);
            }
        }
    }
    complete(&mut w, grid, &mut next, &mut column);
    w.close().unwrap();
}

/// What a reader with ww_tape alone gets: the definition, the timeline of its chunk heads, every chunk's head and
/// numbers.
pub(crate) struct Read {
    shape: SampleShape,
    period: Ratio64,
    scale: Magnitude,
    timeline: SeriesTimeline,
    pub(crate) chunks: Vec<(ChunkHead, Vec<i32>)>,
    /// The flags word of each sample of each chunk, from its flag runs.
    pub(crate) flags: Vec<Vec<u32>>,
}

pub(crate) fn read(bytes: &[u8]) -> Read {
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1);
    let mut def = None;
    let mut chunks = vec![];
    let mut flags = vec![];
    let mut buf = vec![];
    for e in r.entries(0).unwrap() {
        let b = r.read_block(0, &e, &mut buf).unwrap();
        match b.kind {
            BlockKind::Records => {
                for rec in b.records() {
                    let rec = rec.unwrap();
                    if rec.track == RecordTrack::Definitions {
                        let d = DescribeOwned::from_ww_bytes_owned(rec.item).unwrap();
                        if let DescribeOwned::Track(t) = d
                            && let ww_tape::TrackKindOwned::Series(s) = t.kind
                            && let ww_tape::ItemsOwned::Numbers { element, .. } = t.items
                        {
                            def = Some((SampleShape::new(element, s.channels.0), s));
                        }
                    } else {
                        assert_ne!(rec.track.get(), TRACK, "a series track has no records");
                    }
                }
            }
            BlockKind::Series => {
                let c = b.chunk().unwrap();
                let head = c.head();
                let (shape, _) = def.as_ref().expect("describe before chunks");
                let col = c.column(0).unwrap();
                assert_eq!(col.kind, ColumnKind::Samples);
                let s = Samples::of(&col, *shape, head.count as usize).unwrap();
                let mut out = vec![0i32; head.count as usize * s.lanes()];
                s.decode(0, &mut out).unwrap();
                let runs = c.flag_runs().unwrap();
                flags.push((0..head.count).map(|i| runs.flags_at(i)).collect());
                chunks.push((head, out));
            }
            _ => {}
        }
    }
    let (shape, def) = def.expect("a series track");
    let (timeline, errors) = SeriesTimeline::from_chunks(def.period, chunks.iter().map(|(h, _)| h));
    assert!(errors.is_empty(), "{errors:?}");
    Read {
        shape,
        period: def.period,
        scale: def.scale,
        timeline,
        chunks,
        flags,
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ww_tape_series_{name}_{}", std::process::id()));
    _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn series_reads_back_to_samples_ticks_and_scales() {
    let dir = scratch("read");
    let path = dir.join("s.wwt");
    write(&path);
    let bytes = std::fs::read(&path).unwrap();
    let got = read(&bytes);
    assert_eq!(got.shape, SampleShape::new(i32::ELEMENT, CHANNELS));
    assert_eq!(got.period, period());
    assert_eq!(got.scale, Magnitude::pow10(-6));

    let micro = Magnitude::pow10(-6);
    let milli = Magnitude::pow10(-3);
    let p = period();
    let t = &got.timeline;
    // the three stretches: start, prefix change on the same grid, gap
    let s = t.stretches();
    assert_eq!(s.len(), 3);
    let first = SeriesGrid::start(0, START, micro);
    assert_eq!(
        (s[0].first_item.get(), s[0].end_item.get(), s[0].grid),
        (0, 320, first)
    );
    assert_eq!(
        (s[1].first_item.get(), s[1].end_item.get(), s[1].grid),
        (320, 480, first.rescaled(milli))
    );
    let after_gap = first.tick(p, ItemNum::new(479)).unwrap() + GAP;
    assert_eq!(s[2].grid, SeriesGrid::start(480, after_gap, micro));
    assert!(!t.gap_before(1) && t.gap_before(2));

    let mut index = 0u64;
    for ((head, numbers), flags) in got.chunks.iter().zip(&got.flags) {
        let want: Vec<u32> = (index..index + u64::from(head.count))
            .map(flags_of)
            .collect();
        assert_eq!(*flags, want, "flags of the chunk from {index}");
        assert_eq!(
            head.first_item,
            ItemNum::new(index),
            "chunks follow each other"
        );
        // each chunk times and scales its samples alone
        let grid = SeriesGrid::of_chunk(head, p).unwrap();
        assert_eq!(Some(grid.scale), t.scale(ItemNum::new(index)));
        for (k, sample) in numbers.chunks(CHANNELS as usize).enumerate() {
            let i = index + k as u64;
            for (c, n) in sample.iter().enumerate() {
                assert_eq!(*n, value(i, c as u32), "sample {i} channel {c}");
            }
            let (grid, scale) = match i {
                0..320 => (
                    START + p.apply_rounded(i as i64, ww_tape::Rounding::Floor).unwrap(),
                    micro,
                ),
                320..480 => (
                    START + p.apply_rounded(i as i64, ww_tape::Rounding::Floor).unwrap(),
                    milli,
                ),
                _ => (
                    after_gap
                        + p.apply_rounded(i as i64 - 480, ww_tape::Rounding::Floor)
                            .unwrap(),
                    micro,
                ),
            };
            assert_eq!(t.tick(ItemNum::new(i)), Some(grid), "tick of sample {i}");
            assert_eq!(t.scale(ItemNum::new(i)), Some(scale), "scale of sample {i}");
        }
        index += u64::from(head.count);
    }
    assert_eq!(index, 640);
    _ = std::fs::remove_dir_all(&dir);
}

/// Bytes that count what is read of them.
struct Counted<'a> {
    bytes: &'a [u8],
    read: std::cell::Cell<u64>,
    reads: std::cell::Cell<u64>,
}

impl ww_tape::ByteSource for Counted<'_> {
    type Error = ();

    fn size(&self) -> Result<u64, ()> {
        Ok(self.bytes.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ()> {
        let at = offset as usize;
        buf.copy_from_slice(self.bytes.get(at..at + buf.len()).ok_or(())?);
        self.read.set(self.read.get() + buf.len() as u64);
        self.reads.set(self.reads.get() + 1);
        Ok(())
    }
}

/// `bytes` with a bit of the first stretch row of `track_id` flipped in the final index of piece 0.
fn without_stretches(bytes: &[u8], track_id: ww_tape::TrackId) -> Vec<u8> {
    let r = TapeReader::open(bytes).unwrap();
    let at = (r.pieces()[0].start + r.pieces()[0].close.as_ref().unwrap().0.final_index.unwrap())
        as usize;
    let ix = ww_tape::IndexBlock::read_head(&bytes[at..]).unwrap();
    let (from, n) =
        ix.stretches_range(&ix.list(track_id, ww_tape::index::ListKey::SERIES).unwrap());
    assert!(n > 0, "the track states its stretches");
    let mut out = bytes.to_vec();
    out[at + from] ^= 1;
    out
}

/// The reads of `bytes`' timeline of track `track_id` from a closed piece's final index: its head and the track's
/// stretch rows, fewer bytes than one chunk of `want`'s.
fn index_reads(bytes: &[u8], track_id: TrackId, want: &Read) -> u64 {
    let src = Counted {
        bytes,
        read: 0.into(),
        reads: 0.into(),
    };
    let r = TapeReader::open(&src).unwrap();
    let (read0, reads0) = (src.read.get(), src.reads.get());
    let (timeline, errors) = r.series_timeline(0, track_id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(timeline, want.timeline);
    assert!(
        (src.read.get() - read0) * (want.chunks.len() as u64) < (bytes.len() as u64),
        "{} bytes read",
        src.read.get() - read0
    );
    src.reads.get() - reads0
}

/// The timeline from a closed piece's final index is the one from whole blocks and reads no chunk head: the stretches
/// say each chunk's grid, so a damaged head changes nothing.
#[test]
fn series_timeline_of_a_closed_piece_reads_the_stretches() {
    let dir = scratch("stretches");
    let path = dir.join("s.wwt");
    write(&path);
    let bytes = std::fs::read(&path).unwrap();
    let want = read(&bytes);
    let track_id = want.chunks[0].0.track_id;
    let src = Counted {
        bytes: &bytes,
        read: 0.into(),
        reads: 0.into(),
    };
    let r = TapeReader::open(&src).unwrap();
    let stretches = r.series_stretches(0, track_id).unwrap().unwrap();
    assert_eq!(
        stretches
            .iter()
            .map(|s| s.end_item.get() - s.first_item.get())
            .sum::<u64>(),
        want.chunks
            .iter()
            .map(|(h, _)| u64::from(h.count))
            .sum::<u64>(),
        "the stretches hold every sample"
    );
    index_reads(&bytes, track_id, &want);
    // every chunk's head damaged: the timeline is the same
    let mut bad = bytes.clone();
    for e in r.track_entries(0, track_id).unwrap() {
        bad[(e.offset + 60) as usize] ^= 1;
    }
    let damaged = TapeReader::open(&bad[..]).unwrap();
    let (timeline, errors) = damaged.series_timeline(0, track_id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(timeline, want.timeline);

    assert!(!damaged.verify(0).unwrap().holds);
    _ = std::fs::remove_dir_all(&dir);
}

/// Where its stretch rows don't read, the timeline reads two reads per chunk whose head it reads, its header and its
/// head (up to the payload, past the alignment padding), none of its samples, and only the first chunk's and those
/// marked a grid start. A damaged payload doesn't change it, nor does a damaged head it doesn't read; a damaged head
/// it reads loses its chunk, and the samples around it keep their grid.
#[test]
fn series_timeline_reads_the_index_and_grid_start_heads() {
    let dir = scratch("heads");
    let path = dir.join("s.wwt");
    write(&path);
    let bytes = std::fs::read(&path).unwrap();
    let want = read(&bytes);
    let track_id = want.chunks[0].0.track_id;
    let index_reads = index_reads(&bytes, track_id, &want);
    // a stretch row damaged: the entries read, the stretches don't, and the timeline reads heads
    let bytes = without_stretches(&bytes, track_id);
    let src = Counted {
        bytes: &bytes,
        read: 0.into(),
        reads: 0.into(),
    };
    let r = TapeReader::open(&src).unwrap();
    assert!(r.series_stretches(0, track_id).is_err());
    let entries = r.track_entries(0, track_id).unwrap();
    let chunks: Vec<_> = entries
        .iter()
        .filter(|e| e.kind == BlockKind::Series)
        .collect();
    assert_eq!(chunks.len(), want.chunks.len());
    let (read0, reads0) = (src.read.get(), src.reads.get());
    let (timeline, errors) = r.series_timeline(0, track_id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(timeline, want.timeline);
    let head_bytes = src.read.get() - read0;
    let block_bytes: u64 = chunks.iter().map(|e| u64::from(e.len)).sum();
    // the stretches tried as above, the track's index entries again, then two reads per head read: the first
    // chunk's and the marked ones'
    let heads = chunks
        .iter()
        .enumerate()
        .filter(|(k, e)| *k == 0 || e.grid_start)
        .count() as u64;
    assert!(
        heads < chunks.len() as u64,
        "{heads} heads of {}",
        chunks.len()
    );
    assert!(src.reads.get() - reads0 <= index_reads + 2 * heads + 4);
    assert!(head_bytes < block_bytes);

    // a flipped bit in a payload: the head still reads; in a head: that chunk is lost, with its error
    let mut buf = Vec::new();
    let e = chunks[1];
    let payload_at = {
        let b = r.read_block(0, e, &mut buf).unwrap();
        b.chunk().unwrap().payload_offset() as u64
    };
    let mut bad = bytes.clone();
    bad[(e.offset + payload_at) as usize] ^= 1;
    let r = TapeReader::open(&bad[..]).unwrap();
    assert!(r.read_block(0, e, &mut buf).is_err());
    assert_eq!(r.read_chunk_head(0, e, &mut buf).unwrap(), want.chunks[1].0);
    let (timeline, errors) = r.series_timeline(0, track_id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(timeline, want.timeline);
    // a head not read: the entries say its grid
    assert!(!e.grid_start);
    let mut bad = bytes.clone();
    bad[(e.offset + 60) as usize] ^= 1;
    let r = TapeReader::open(&bad[..]).unwrap();
    let (timeline, errors) = r.series_timeline(0, track_id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(timeline, want.timeline);
    // the first chunk's head, read
    let first = chunks[0];
    let mut bad = bytes.clone();
    bad[(first.offset + 60) as usize] ^= 1;
    let r = TapeReader::open(&bad[..]).unwrap();
    let (timeline, errors) = r.series_timeline(0, track_id, period()).unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let lost = &want.chunks[0].0;
    assert_eq!(timeline.stretch_of(lost.first_item), None);
    // the next chunk's head is read: the samples after the lost ones keep their grid
    for (h, _) in &want.chunks[1..] {
        for i in [
            h.first_item,
            h.first_item.saturating_add(u64::from(h.count) - 1),
        ] {
            assert_eq!(
                timeline.tick(i),
                want.timeline.tick(i),
                "tick of sample {i}"
            );
        }
    }
    _ = std::fs::remove_dir_all(&dir);
}

/// The same recording gives the same bytes, and they are golden/v1-series.hex's (`WW_TAPE_GOLDEN=update` rewrites
/// it): one block per line, in hex.
#[test]
fn series_file_is_deterministic_and_golden() {
    let dir = scratch("golden");
    let (a, b) = (dir.join("a.wwt"), dir.join("b.wwt"));
    write(&a);
    write(&b);
    let bytes = std::fs::read(&a).unwrap();
    assert_eq!(
        bytes,
        std::fs::read(&b).unwrap(),
        "two writes of the same series"
    );
    let mut hex = String::new();
    let mut rd = FileBlocks::with_recovery(&bytes[..], Recovery::Prefix);
    while let Some(block) = rd.next_block() {
        push_hex(&mut hex, block.unwrap().bytes());
        hex.push('\n');
    }
    let golden =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ww_tape/golden/v1-series.hex");
    if std::env::var("WW_TAPE_GOLDEN").as_deref() == Ok("update") {
        std::fs::write(&golden, &hex).unwrap();
    }
    let want = std::fs::read_to_string(&golden)
        .expect("golden/v1-series.hex: run with WW_TAPE_GOLDEN=update");
    assert_eq!(
        hex, want,
        "the format changed: bytes differ from golden/v1-series.hex"
    );
    let want: Vec<u8> = want
        .lines()
        .flat_map(|l| {
            (0..l.len())
                .step_by(2)
                .map(move |i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
        })
        .collect();
    assert_eq!(read(&want).chunks.len(), read(&bytes).chunks.len());
    _ = std::fs::remove_dir_all(&dir);
}

/// A series track has no records and holds only series chunks whose ticks are on their grid.
#[test]
fn writer_refuses_what_a_series_track_does_not_hold() {
    let dir = scratch("refuse");
    let mut w = ww_tape_fs::writer::create(&dir.join("r.wwt"), SyncPolicy::None).unwrap();
    w.set_session(crate::id(0).session).unwrap();
    let defs = series_defs();
    let grid = series_def().first_grid(START);
    let (first_tick, last_tick) = grid.chunk_ticks(period(), ItemNum::new(0), 4).unwrap();
    let head = ChunkHead {
        kind: BlockKind::Series,
        track_id: series_id(),
        track_number: TrackNum::new(TRACK),
        first_item: ItemNum::new(0),
        count: 4,
        first_tick,
        last_tick,
        latest_end: last_tick,
        time_mode: 0,
        end_mode: EndMode::Absent,
        grid: Some(grid),
        tile: ww_tape::TileCoords::NONE,
        level: 0,
    };
    let bytes = [0u8; 32];
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len: bytes.len(),
    };
    let off_grid = ChunkHead {
        last_tick: last_tick + 1,
        latest_end: last_tick + 1,
        ..head
    };
    assert!(matches!(
        w.write_chunk(defs, &off_grid, &[(spec, &bytes)]),
        Err(ww_tape::WriteError::Describe(
            ww_tape::DescribeError::Kind {
                track: TRACK_NUM,
                error: ww_tape::SeriesError::ChunkTicks { first_item }
            }
        )) if first_item == ItemNum::ZERO
    ));
    // an events chunk on the series track
    let events = ChunkHead {
        kind: BlockKind::Events,
        grid: None,
        ..head
    };
    let starts = ColumnSpec {
        kind: ColumnKind::Starts,
        ..spec
    };
    assert!(matches!(
        w.write_chunk(defs, &events, &[(starts, &bytes)]),
        Err(ww_tape::WriteError::Describe(
            ww_tape::DescribeError::WrongKind { track: TRACK_NUM }
        ))
    ));
    // a put: the track is not a state track
    assert!(
        w.put(defs, TrackNum::new(TRACK), START, &[1, 2, 3])
            .is_err()
    );
    w.write_chunk(defs, &head, &[(spec, &bytes)]).unwrap();
    // a record in a caller's block
    let mut buf = [0u8; 128];
    let mut b =
        ww_tape::BlockWriter::new(&mut buf, BlockKind::Records, w.next_id(), &[CLOCK]).unwrap();
    b.push(
        TrackNum::new(TRACK),
        ww_tape::ClockTime::new(CLOCK, START),
        &[b"x"],
    )
    .unwrap();
    let len = b.finish();
    assert!(matches!(
        w.write_block(defs, &buf[..len]),
        Err(ww_tape::WriteError::Describe(
            ww_tape::DescribeError::WrongKind { track: TRACK_NUM }
        ))
    ));
    _ = std::fs::remove_dir_all(&dir);
}

/// A caller's block gets its CRCs checked once: a series chunk with one payload byte flipped is refused by
/// `write_block`, `adopt_block` and `defer_block`; the same chunk of another session intact is adopted, renumbered
/// into the writer's session.
#[test]
fn caller_chunks_are_checked_once() {
    let dir = scratch("caller");
    let mut w = ww_tape_fs::writer::create(&dir.join("c.wwt"), SyncPolicy::None).unwrap();
    w.set_session(crate::id(0).session).unwrap();
    let defs = series_defs();
    let grid = series_def().first_grid(START);
    let (first_tick, last_tick) = grid.chunk_ticks(period(), ItemNum::new(0), 4).unwrap();
    let head = ChunkHead {
        kind: BlockKind::Series,
        track_id: series_id(),
        track_number: TrackNum::new(TRACK),
        first_item: ItemNum::new(0),
        count: 4,
        first_tick,
        last_tick,
        latest_end: last_tick,
        time_mode: 0,
        end_mode: EndMode::Absent,
        grid: Some(grid),
        tile: ww_tape::TileCoords::NONE,
        level: 0,
    };
    let samples = [3u8; 32];
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len: samples.len(),
    };
    let mut good = vec![0u8; ww_tape::chunk::chunk_len(&head, &[spec], 0)];
    let theirs = ww_tape::BlockId::new(ww_tape::SessionTag::writable(99), 41);
    let n = ww_tape::chunk::write_chunk(&mut good, theirs, &head, &[(spec, &samples)], 0).unwrap();
    good.truncate(n);
    // the track's first chunk starts its grid
    ww_tape::mark_grid_start(&mut good, true).unwrap();
    let at = ww_tape::Block::read(&good)
        .unwrap()
        .chunk()
        .unwrap()
        .payload_offset();
    let mut bad = good.clone();
    bad[at] ^= 1;
    let crc = |r: Result<_, ww_tape::WriteError<_>>| {
        matches!(
            r,
            Err(ww_tape::WriteError::Block(ww_tape::BlockError::BadCrc))
        )
    };
    assert!(crc(w.write_block(defs, &bad)));
    assert!(crc(w.adopt_block(defs, &bad)));
    assert!(crc(w.defer_block(defs, bad.clone()).map(|()| None)));
    let placed = w.adopt_block(defs, &good).unwrap().unwrap();
    w.close().unwrap();
    let bytes = std::fs::read(dir.join("c.wwt")).unwrap();
    let r = TapeReader::open(&bytes[..]).unwrap();
    let mut buf = vec![];
    let entry = r
        .entries(0)
        .unwrap()
        .into_iter()
        .find(|e| e.offset == placed.offset)
        .unwrap();
    let b = r.read_block(0, &entry, &mut buf).unwrap();
    assert!(b.is_intact());
    assert_eq!(
        b.session,
        crate::id(0).session,
        "renumbered into the writer's session"
    );
    assert_eq!(b.chunk().unwrap().head(), head);
    _ = std::fs::remove_dir_all(&dir);
}

/// A chunk that can't be a block is refused before anything is allocated or written: a grid whose scale doesn't
/// encode in `SCALE_LEN_MAX` bytes, and a column longer than a block.
#[test]
fn writer_refuses_chunks_too_long_without_a_panic() {
    let dir = scratch("too_long");
    let mut w = ww_tape_fs::writer::create(&dir.join("t.wwt"), SyncPolicy::None).unwrap();
    w.set_session(crate::id(0).session).unwrap();
    w.set_alignment(ww_tape::ALIGNMENT).unwrap();
    let defs = series_defs();
    // a product of large-prime ratios: more factors than the scale bytes hold
    let primes = [
        (4_294_967_291, 4_294_967_279),
        (4_294_967_231, 4_294_967_197),
        (4_294_967_189, 4_294_967_161),
        (4_294_967_143, 4_294_967_111),
        (4_294_967_087, 4_294_967_029),
        (4_294_966_997, 4_294_966_981),
        (4_294_966_943, 4_294_966_927),
        (4_294_966_909, 4_294_966_877),
    ];
    let scale = primes
        .iter()
        .fold(Magnitude::ONE, |m, (n, d)| m.mul(Magnitude::ratio(*n, *d)));
    let mut bytes = [0u8; 256];
    assert!(
        scale
            .to_ww_bytes(&mut bytes)
            .map_or(true, |b| b.len() > ww_tape::series::SCALE_LEN_MAX),
        "the scale is longer than a chunk head holds"
    );
    let grid = SeriesGrid::start(0, START, scale);
    let (first_tick, last_tick) = grid.chunk_ticks(period(), ItemNum::new(0), 4).unwrap();
    let head = ChunkHead {
        kind: BlockKind::Series,
        track_id: series_id(),
        track_number: TrackNum::new(TRACK),
        first_item: ItemNum::new(0),
        count: 4,
        first_tick,
        last_tick,
        latest_end: last_tick,
        time_mode: 0,
        end_mode: EndMode::Absent,
        grid: Some(grid),
        tile: ww_tape::TileCoords::NONE,
        level: 0,
    };
    let samples = [0u8; 32];
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len: samples.len(),
    };
    assert!(matches!(
        w.write_chunk(defs, &head, &[(spec, &samples)]),
        Err(ww_tape::WriteError::Describe(
            ww_tape::DescribeError::Kind {
                track: TRACK_NUM,
                error: ww_tape::SeriesError::ScaleTooLong { first_item }
            }
        )) if first_item == ItemNum::ZERO
    ));
    // a column spec longer than a block, its bytes short: refused, not allocated
    let head = ChunkHead {
        grid: Some(series_def().first_grid(START)),
        ..head
    };
    let (first_tick, last_tick) = series_def()
        .first_grid(START)
        .chunk_ticks(period(), ItemNum::new(0), 4)
        .unwrap();
    let head = ChunkHead {
        first_tick,
        last_tick,
        latest_end: last_tick,
        ..head
    };
    let huge = ColumnSpec {
        len: usize::MAX / 2,
        ..spec
    };
    assert!(matches!(
        w.write_chunk(defs, &head, &[(huge, &samples)]),
        Err(ww_tape::WriteError::Chunk(
            ww_tape::chunk::ChunkError::TooLong { .. }
        ))
    ));
    assert_eq!(w.bytes(), 0, "nothing written");
    w.write_chunk(defs, &head, &[(spec, &samples)]).unwrap();
    _ = std::fs::remove_dir_all(&dir);
}

/// Give `w` samples `from..to` as chunks of at most [CHUNK_MAX] on the first grid, each chunk's summary blocks
/// deferred in front of it; the summaries start at `from`. The number of summary blocks given.
fn summarized(w: &mut TapeWriter<ww_tape_fs::FileSink>, from: u64, to: u64) -> usize {
    use ww_tape_summary::{SeriesStart, SeriesStats, SeriesSummaries, SeriesSummarySpec};
    let grid = series_def().first_grid(START);
    let shape = SampleShape::new(i32::ELEMENT, CHANNELS);
    let start = SeriesStart {
        track_id: series_id(),
        track_number: TrackNum::new(TRACK),
        shape,
        first_item: ItemNum::new(from),
        grid,
        period: period(),
        tile: ww_tape::TileCoords::NONE,
        tile_cells: 1,
    };
    let spec = SeriesSummarySpec {
        base_shift: 4,
        stats: SeriesStats::all(i32::ELEMENT),
        clip: None,
    };
    let mut s = SeriesSummaries::<i32>::new(start, spec).unwrap();
    let mut given = 0;
    let mut next = from;
    while next < to {
        let end = (next + CHUNK_MAX).min(to);
        let mut column: Vec<i32> = (next..end)
            .flat_map(|i| (0..CHANNELS).map(move |c| value(i, c)))
            .collect();
        s.push(&column, 0).unwrap();
        for b in s.take_blocks() {
            w.defer_block(series_defs(), b).unwrap();
            given += 1;
        }
        complete(w, grid, &mut next, &mut column);
    }
    s.finish().unwrap();
    for b in s.take_blocks() {
        w.defer_block(series_defs(), b).unwrap();
        given += 1;
    }
    given
}

/// A writer of a new file at `path` with the recording's definitions.
fn created(path: &std::path::Path) -> TapeWriter<ww_tape_fs::FileSink> {
    let mut w = ww_tape_fs::writer::create(path, SyncPolicy::None).unwrap();
    w.set_alignment(ww_tape::ALIGNMENT).unwrap();
    w.set_session(crate::id(0).session).unwrap();
    for d in definitions() {
        match d {
            Describe::Producer(p) => w.set_producer(p.name),
            Describe::Layout(l) => w.set_layout(l).unwrap(),
            _ => {}
        }
    }
    w
}

/// Close rows (number, chunks, first item, items) and summary blocks (first item, level).
type Listed = (Vec<(u32, u32, u64, u64)>, Vec<(u64, u8)>);

/// What the reader lists of `bytes`: the close rows, and the first item and level of each summary block of the
/// series track, read in place.
fn summaries_listed(bytes: &[u8]) -> Listed {
    let r = TapeReader::open(bytes).unwrap();
    assert!(r.verify(0).unwrap().holds);
    let rows = r.pieces()[0]
        .close
        .as_ref()
        .unwrap()
        .1
        .iter()
        .map(|t| (t.track_number.get(), t.chunks, t.first_item.get(), t.items))
        .collect();
    let mut buf = vec![];
    let mut listed: Vec<_> = r
        .track_entries(0, series_id())
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == BlockKind::Summary)
        .map(|e| {
            let b = r.read_block(0, &e, &mut buf).unwrap();
            let head = ww_tape_summary::Summary::of_block(&b).unwrap().head();
            assert_eq!((head.level, head.track_id), (e.level, series_id()));
            (head.first_item.get(), head.level)
        })
        .collect();
    listed.sort_unstable();
    (rows, listed)
}

/// Series chunks and their summary blocks on a file, closed, resumed through `ww_tape_fs` and closed again, read as
/// the same chunks and summaries written by one writer: the samples, the timeline, the close rows and every summary
/// block listed under its track.
#[test]
fn series_and_summaries_across_an_append_read_as_one_writer_wrote_them() {
    let dir = scratch("append");
    let one = dir.join("one.wwt");
    let mut w = created(&one);
    let given_one = summarized(&mut w, 0, 320) + summarized(&mut w, 320, 640);
    w.close().unwrap();
    let path = dir.join("twice.wwt");
    let mut w = created(&path);
    let mut given = summarized(&mut w, 0, 320);
    w.close().unwrap();
    let first = std::fs::read(&path).unwrap();
    let options = ww_tape::WriterOptions {
        layout: Layout::ALIGNED,
        producer: "series".to_owned(),
        ..crate::resume::options(ww_tape::ALIGNMENT)
    };
    let (mut w, resumed) = ww_tape_fs::writer::resume(&path, options).unwrap();
    assert!(resumed.after_close.is_some());
    given += summarized(&mut w, 320, 640);
    w.close().unwrap();
    assert_eq!(given, given_one);
    let (one, twice) = (std::fs::read(&one).unwrap(), std::fs::read(&path).unwrap());
    assert_eq!(
        twice[..first.len()],
        first[..],
        "no byte before the old tail moves"
    );
    assert_eq!(
        TapeReader::open(&twice[..])
            .unwrap()
            .closes(0)
            .unwrap()
            .len(),
        2
    );
    let (a, b) = (read(&one), read(&twice));
    assert_eq!(a.chunks, b.chunks, "heads and samples");
    assert_eq!(a.flags, b.flags, "flags");
    assert_eq!(
        b.chunks
            .iter()
            .map(|(h, _)| u64::from(h.count))
            .sum::<u64>(),
        640
    );
    assert_eq!(a.timeline.stretches(), b.timeline.stretches());
    let (rows_one, listed_one) = summaries_listed(&one);
    let (rows, listed) = summaries_listed(&twice);
    assert_eq!(rows, rows_one, "close rows");
    assert_eq!(listed, listed_one, "summary blocks listed");
    assert_eq!(listed.len(), given);
    assert!(
        listed.iter().any(|(first, _)| *first >= 320),
        "summaries of the append"
    );
    _ = std::fs::remove_dir_all(&dir);
}

/// Listing one level of a series track's summary blocks reads the final index's head, that level's page rows and its
/// pages, and none of the track's chunks' or other levels' rows or entries: each list has its own rows (FMT-22). Every
/// list of the track read page by page gives the track's entries.
#[test]
fn one_summary_level_reads_only_its_own_pages() {
    use ww_tape::index::{ENTRY_LEN, IndexPolicy, ListKey};
    let dir = scratch("level-pages");
    let path = dir.join("levels.wwt");
    let mut w = created(&path);
    w.set_index_policy(IndexPolicy {
        page_entries: exact_units::Count::new(2),
        ..IndexPolicy::default()
    })
    .unwrap();
    summarized(&mut w, 0, 640);
    w.close().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let src = Counted {
        bytes: &bytes,
        read: 0.into(),
        reads: 0.into(),
    };
    let r = TapeReader::open(&src).unwrap();
    let id = series_id();
    let entries = r.track_entries(0, id).unwrap();
    // the level of a summary tree with the most blocks
    let count = |k: ListKey| entries.iter().filter(|e| ListKey::of(e) == k).count();
    let key = entries
        .iter()
        .filter(|e| e.kind == BlockKind::Summary)
        .map(ListKey::of)
        .max_by_key(|k| count(*k))
        .expect("summary blocks");
    let level: Vec<_> = entries
        .iter()
        .filter(|e| ListKey::of(e) == key)
        .copied()
        .collect();
    assert!(level.len() > 2, "{} blocks of {key:?}", level.len());
    // what one call gives and the bytes it reads
    fn cost<T>(src: &Counted<'_>, f: impl FnOnce() -> T) -> (T, u64) {
        let before = src.read.get();
        let out = f();
        (out, src.read.get() - before)
    }
    let none = ListKey { level: 60, ..key };
    let (empty, head) = cost(&src, || r.list_pages(0, id, none).unwrap());
    assert_eq!(empty, vec![]);
    let at = (r.pieces()[0].start + r.pieces()[0].close.as_ref().unwrap().0.final_index.unwrap())
        as usize;
    let ix = ww_tape::IndexBlock::read_head(&bytes[at..]).unwrap();
    let rows = |k: ListKey| ix.rows_range(&ix.list(id, k).unwrap()).1 as u64;
    let lists: Vec<_> = ix.track_lists(id).collect();
    assert!(lists.len() > 2, "chunks and summary levels: {lists:?}");
    let (pages, listed) = cost(&src, || r.list_pages(0, id, key).unwrap());
    assert_eq!(listed - head, rows(key), "the head and that level's rows");
    let all_rows: u64 = lists.iter().map(|l| rows(l.key)).sum();
    assert!(
        all_rows > 2 * rows(key),
        "{all_rows} bytes of rows, {} of the level",
        rows(key)
    );
    let mut got = vec![];
    for page in &pages {
        assert_eq!(page.key, key);
        let (page_entries, read) = cost(&src, || r.page_entries(0, page).unwrap());
        got.extend(page_entries);
        assert_eq!(
            read,
            (page.count * ENTRY_LEN) as u64,
            "a page reads its entries alone"
        );
    }
    assert_eq!(got, level);
    // the list read whole: the head and its entries
    let (whole_list, whole) = cost(&src, || r.list_entries(0, id, key).unwrap());
    assert_eq!(whole_list, level);
    assert_eq!(whole - head, (level.len() * ENTRY_LEN) as u64);
    // every list of the track, page by page, merged by offset: the track's entries
    let mut merged: Vec<_> = r
        .track_pages(0, id)
        .unwrap()
        .iter()
        .flat_map(|p| r.page_entries(0, p).unwrap())
        .collect();
    merged.sort_by_key(|e| e.offset);
    assert_eq!(merged, entries);
    _ = std::fs::remove_dir_all(&dir);
}
