//! The RF signal both IQ cases record: complex samples from a software-defined radio's front end.
//!
//! The front end's analog-to-digital converter gives 12 bits per component in 16-bit words, so a sample is a
//! `ComplexI16` of values within ±2047. The band holds three steady carriers, noise of a few steps and five bursts of
//! 2 ms a minute, each a pure function of the sample's number ([Signal::fill]), so any part of the capture is made alone and
//! every capture is the same. The frequencies are fractions of the rate, so a capture at a lower rate ([Rf::scaled])
//! holds the same signal, sample for sample.
//!
//! [Rf] says what is captured and how a chunk of the track `iq` is encoded ([Rf::encode_chunk]), with summary nodes
//! of 1024 samples holding the mean and the largest power of each ([summaries]). The RF capture (`example_rf`)
//! records one stream; the wideband receiver (`example_wideband`) records a stream per channel
//! ([Signal::channel]).

use ww_tape::ItemNum;

use core::f64::consts::PI;
use core::time::Duration;
use ww_tape::TrackNum;

use shrink_wrap::prelude::*;
use ww_tape::chunk::ChunkHead;
use ww_tape::samples::{Scalar, encode, max_encoded_len};
use ww_tape::summary::{SeriesStats, SeriesSummarySpec};
use ww_tape::{
    BlockKind, ClockNum, ClockOrigin, ClockSpec, Codec, ColumnKind, ColumnSpec, Definitions,
    ElementDesc, EndMode, GridDef, Items, Magnitude, Ratio64, SampleShape, Segment, SeriesGrid,
    TrackKey, TrackKind, TrackRepeat, TrackSpec, clock_key, track_key,
};
use ww_tape_summary::{SeriesStart, SeriesSummaries};

use crate::hash;

/// Samples at `rate_hz` in `length`, the last one not whole left out.
pub fn samples_in(rate_hz: u32, length: Duration) -> u64 {
    u64::try_from(u128::from(rate_hz) * length.as_nanos() / 1_000_000_000).unwrap_or(u64::MAX)
}

/// The root of the front end's API: its track and clock keys start from it.
pub const API_ROOT: u64 = 0x5d12_0001;
/// The shape of a sample of `iq`: one [IQ_ELEMENT].
pub const fn iq_shape() -> SampleShape {
    SampleShape {
        element: IQ_ELEMENT,
        channels: 1,
    }
}

// --8<-- [start:element]
/// The element of `iq`'s items: I and Q side by side, a 16-bit signed integer each.
pub const IQ_ELEMENT: ElementDesc = ElementDesc::of_scalar(Scalar::I16, 2);
// --8<-- [end:element]
/// The largest magnitude of a component: the converter's 12 bits, signed.
pub const FULL_SCALE: i16 = 2047;

/// Entries of the sine table the carriers read: a quarter of a turn is 1024 of them.
const TABLE_LEN: usize = 4096;
const _: () = assert!(TABLE_LEN == 4096, "the table's turn divides by 4096.0");
/// The carriers: each a frequency as a fraction of the rate (turns per sample, of 2^32) and an amplitude in steps.
const CARRIERS: [(i64, i64, i16); 3] = [(1, 8, 600), (-3, 20, 300), (7, 25, 150)];
/// The bursts: where each starts into each minute of the capture.
pub const BURST_STARTS: [Duration; 5] = [
    Duration::from_millis(7_300),
    Duration::from_millis(19_040),
    Duration::from_millis(33_610),
    Duration::from_millis(41_220),
    Duration::from_millis(52_870),
];
/// How long a burst lasts.
pub const BURST_LENGTH: Duration = Duration::from_millis(2);
/// The burst's carrier, turns per sample, and its amplitude in steps.
const BURST: (i64, i64, i16) = (1, 16, 900);
/// The noise's seed.
const NOISE_SEED: u64 = 0x1f;

// --8<-- [start:rf_item]
/// An RF capture: its rate, its length and how it is stored.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Rf {
    /// Complex samples per second; it divides 10^9, so a sample period is a whole number of ns.
    pub rate_hz: u32,
    /// Length of the capture.
    pub length: Duration,
    /// Samples per series chunk.
    pub chunk_samples: u32,
    /// The codec of the samples.
    pub codec: Codec,
    /// `iq` carries summaries.
    pub summaries: bool,
}
// --8<-- [end:rf_item]

impl Rf {
    /// A minute at 20 MS/s, 80 MB/s of samples: chunks of 10 ms, the samples packed at 12 bits as the converter gives
    /// them ([Codec::PACKED12_LSB]), with summaries.
    pub const fn capture() -> Self {
        Self::at(20_000_000)
    }

    /// A minute at `rate_hz` samples a second, chunks of 10 ms.
    pub const fn at(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            length: Duration::from_secs(60),
            chunk_samples: rate_hz / 100,
            codec: Codec::PACKED12_LSB,
            summaries: true,
        }
    }

    /// The capture at `1/k` of its rate: the same signal and chunks of the same time. None when `k` doesn't divide
    /// the rate into a whole number of samples per chunk.
    pub fn scaled(k: u32) -> Option<Self> {
        let full = Self::capture();
        if k == 0 || !full.rate_hz.is_multiple_of(k) || !full.chunk_samples.is_multiple_of(k) {
            return None;
        }
        Some(Self {
            rate_hz: full.rate_hz / k,
            chunk_samples: full.chunk_samples / k,
            ..full
        })
    }

    /// The same capture cut to `length`.
    pub const fn length(self, length: Duration) -> Self {
        Self { length, ..self }
    }

    /// The same capture with its samples in `codec`.
    pub const fn codec(self, codec: Codec) -> Self {
        Self { codec, ..self }
    }

    /// Samples in the capture.
    pub fn count(&self) -> u64 {
        samples_in(self.rate_hz, self.length)
    }

    /// Ticks of the front end's sample clock (ns) from one sample to the next.
    pub fn period(&self) -> Option<Ratio64> {
        Ratio64::new(1_000_000_000, u64::from(self.rate_hz))
    }

    /// The track `iq`'s definition.
    pub fn def(&self) -> Option<GridDef<'static>> {
        // --8<-- [start:def]
        let def = GridDef {
            channels: UNib32(1), // one sample of IQ_ELEMENT at a time
            period: Ratio64::new(1_000_000_000, u64::from(self.rate_hz))?, // 50 ns at 20 MS/s
            scale: Magnitude::ONE, // one step of the converter
            summaries: self.summaries.then(summaries), // extremes and power per 1024 samples
            media: None,
            axes: RefVec::new(), // no fixed axes: a series
        };
        // --8<-- [end:def]
        Some(def)
    }

    /// The front end's definitions: its sample clock in ns since the capture starts, and the track `iq` of
    /// `ComplexI16` samples on it; with the number `iq` was given.
    pub fn definitions<E>(&self) -> Result<(Definitions, TrackNum), RfError<E>> {
        let mut defs = Definitions::new();
        let clock = defs.define_clock(clock())?;
        let iq = defs.define_track(self.iq_track(clock)?)?;
        Ok((defs, iq))
    }

    /// The track `iq` of `ComplexI16` samples on clock `clock`.
    pub fn iq_track<E>(&self, clock: ClockNum) -> Result<TrackSpec<'static>, RfError<E>> {
        let def = self.def().ok_or(RfError::Settings("the rate is 0"))?;
        Ok(TrackSpec {
            key: iq_key(),
            clock,
            dimensions: RefVec::Slice { slice: &[] },
            items: Items::Numbers {
                element: IQ_ELEMENT,
                unit: None,
            },
            label: "iq",
            repeat: TrackRepeat::Stream,
            kind: TrackKind::Series(def),
            relations: RefVec::Slice { slice: &[] },
            owner: [0; 32],
            defined_twice: false,
        })
    }

    /// The signal of this capture.
    pub fn signal(&self) -> Signal {
        Signal::new(self.rate_hz)
    }

    /// Every sample of the capture, I and Q interleaved.
    pub fn samples(&self) -> Vec<i16> {
        let mut out = vec![0; usize::try_from(self.count() * 2).unwrap_or(0)];
        self.signal().fill(0, &mut out);
        out
    }

    /// Chunks in the capture.
    pub fn chunks(&self) -> u64 {
        self.count().div_ceil(u64::from(self.chunk_samples.max(1)))
    }

    /// The samples of chunk `k`: its first sample and its count.
    pub fn chunk_range(&self, k: u64) -> (u64, u32) {
        let first = k * u64::from(self.chunk_samples);
        let count = (self.count().saturating_sub(first)).min(u64::from(self.chunk_samples));
        (first, u32::try_from(count).unwrap_or(0))
    }

    /// Encode `values`, the samples from `first` on of track `iq`, into `bytes`: the chunk's head and its column,
    /// `bytes` cut to the column's length.
    pub fn encode_chunk<E>(
        &self,
        iq: TrackNum,
        first: u64,
        values: &[i16],
        bytes: &mut Vec<u8>,
    ) -> Result<(ChunkHead, ColumnSpec), RfError<E>> {
        let def = self.def().ok_or(RfError::Settings("the rate is 0"))?;
        let shape = iq_shape();
        let count = values.len() / 2;
        bytes.resize(max_encoded_len(self.codec, shape, count)?, 0);
        let len = encode(self.codec, shape, values, bytes)?;
        bytes.truncate(len);
        let count = u32::try_from(count).map_err(|_e| RfError::Settings("a chunk too long"))?;
        let grid: SeriesGrid = def.first_grid(0);
        let (first_tick, last_tick) = grid.chunk_ticks(def.period, ItemNum::new(first), count)?;
        let head = ChunkHead {
            kind: BlockKind::Series,
            track_id: iq_key().id(),
            track_number: iq,
            first_item: ItemNum::new(first),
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
            codec: self.codec,
            param: 0,
            len: bytes.len(),
        };
        Ok((head, spec))
    }

    /// The summaries of track `iq`, empty, when the capture has them.
    pub fn summary_builder<E>(
        &self,
        iq: TrackNum,
    ) -> Result<Option<SeriesSummaries<i16>>, RfError<E>> {
        let Some(def) = self.def().filter(|_| self.summaries) else {
            return Ok(None);
        };
        let start = SeriesStart {
            track_id: iq_key().id(),
            track_number: iq,
            shape: iq_shape(),
            first_item: ItemNum::new(0),
            grid: def.first_grid(0),
            period: def.period,
            tile: ww_tape::TileCoords::NONE,
            tile_cells: 1,
        };
        Ok(Some(SeriesSummaries::new(start, summaries())?))
    }
}

/// The front end's sample clock: ns since the capture starts.
pub fn clock() -> ClockSpec<'static> {
    ClockSpec {
        key: clock_key(API_ROOT, &[Segment::Name("sample_clock")], 1),
        rate: Magnitude::pow10(9).into(),
        resolution: Magnitude::pow10(-9).into(),
        origin: ClockOrigin::Boot,
        label: "front end ns",
        owner: [0; 32],
    }
}

/// The key of the track `iq`.
pub fn iq_key() -> TrackKey {
    track_key(API_ROOT, &[Segment::Name("iq")])
}

/// The summaries of `iq`: per node of 1024 samples the smallest and largest I and Q, and the mean and largest power
/// `I² + Q²`.
pub fn summaries() -> SeriesSummarySpec {
    SeriesSummarySpec {
        base_shift: 10,
        stats: SeriesStats {
            min: true,
            max: true,
            sum: false,
            sum_sq: false,
            clipped: false,
            flags: false,
            power_mean: true,
            power_max: true,
        },
        clip: None,
    }
}

/// The signal of a capture at a rate: the carriers' sine table and where the bursts fall.
#[derive(Clone, Debug)]
pub struct Signal {
    table: Vec<i32>,
    /// Samples in a minute.
    minute: u64,
    /// Each burst's samples in its minute, first to end.
    bursts: Vec<(u64, u64)>,
    /// The noise's seed.
    noise_seed: u64,
}

/// Turns per sample of `num/den` of the rate, of 2^32: a negative fraction turns the other way.
fn turns(num: i64, den: i64) -> u32 {
    let t = (num << 32) / den;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a turn modulo 2^32: the wrap is the phase"
    )]
    let v = t as u32;
    v
}

impl Signal {
    /// The signal at `rate_hz` samples a second.
    pub fn new(rate_hz: u32) -> Self {
        Self::channel(rate_hz, 0)
    }

    /// The signal of channel `channel` of a receiver with several, at `rate_hz` samples a second: the same carriers
    /// and bursts, its own noise. Channel 0 is [Self::new]'s signal.
    pub fn channel(rate_hz: u32, channel: u32) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a sine times 2^15 is within i32"
        )]
        let table = (0..TABLE_LEN)
            .map(|i| {
                let turn = f64::from(u16::try_from(i).unwrap_or(0)) / 4096.0;
                libm::round(libm::sin(2.0 * PI * turn) * 32_768.0) as i32
            })
            .collect();
        let at = |d: Duration| samples_in(rate_hz, d);
        let bursts = BURST_STARTS
            .iter()
            .map(|&start| (at(start), at(start + BURST_LENGTH)))
            .collect();
        Self {
            table,
            minute: u64::from(rate_hz) * 60,
            bursts,
            noise_seed: NOISE_SEED ^ (u64::from(channel) << 32),
        }
    }

    /// `amplitude` times the sine and cosine of a carrier of `inc` turns per sample at sample `n`.
    #[inline(always)]
    fn carrier(&self, n: u64, inc: u32, amplitude: i16) -> (i32, i32) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the phase is the turn modulo 2^32"
        )]
        let phase = n.wrapping_mul(u64::from(inc)) as u32;
        let i = (phase >> 20) as usize;
        let sin = self.table.get(i).copied().unwrap_or(0);
        let cos = self
            .table
            .get((i + TABLE_LEN / 4) % TABLE_LEN)
            .copied()
            .unwrap_or(0);
        let a = i32::from(amplitude);
        ((a * cos) >> 15, (a * sin) >> 15)
    }

    /// Fill `out` with the samples from `first` on, I and Q interleaved: `out.len() / 2` samples.
    pub fn fill(&self, first: u64, out: &mut [i16]) {
        let carriers = CARRIERS.map(|(num, den, a)| (turns(num, den), a));
        for (n, iq) in (first..).zip(out.as_chunks_mut::<2>().0) {
            let (mut i, mut q) = (0, 0);
            for &(inc, a) in &carriers {
                let (ci, cq) = self.carrier(n, inc, a);
                i += ci;
                q += cq;
            }
            let noise = hash(self.noise_seed, n);
            let gauss = |shift: u32| {
                // a sum of four bytes: near a normal of 148 steps, divided to about 6
                let b = |k: u32| {
                    i32::from(u8::try_from((noise >> (shift + 8 * k)) & 0xff).unwrap_or(0))
                };
                (b(0) + b(1) + b(2) + b(3) - 510) / 24
            };
            i += gauss(0);
            q += gauss(32);
            *iq = [component(i), component(q)];
        }
        let end = first + (out.len() / 2) as u64;
        let (num, den, a) = BURST;
        let inc = turns(num, den);
        let minutes = (first / self.minute.max(1))..end.div_ceil(self.minute.max(1));
        let bursts = minutes.flat_map(|m| {
            let at = m * self.minute;
            self.bursts.iter().map(move |&(b0, b1)| (at + b0, at + b1))
        });
        for (b0, b1) in bursts {
            for n in b0.max(first)..b1.min(end) {
                let (ci, cq) = self.carrier(n, inc, a);
                let k = usize::try_from(n - first).unwrap_or(0) * 2;
                if let Some([vi, vq]) = out.get_mut(k..k + 2) {
                    *vi = component(i32::from(*vi) + ci);
                    *vq = component(i32::from(*vq) + cq);
                }
            }
        }
    }
}

/// A component as the converter gives it: clipped to its 12 bits.
fn component(v: i32) -> i16 {
    let full = i32::from(FULL_SCALE);
    i16::try_from(v.clamp(-full, full)).unwrap_or(0)
}

/// Why a capture could not be recorded or read: `E` is the sink's or the source's error.
#[derive(Debug)]
#[non_exhaustive]
pub enum RfError<E = core::convert::Infallible> {
    /// A setting of [Rf] the capture can't be made with, or a piece that isn't one.
    Settings(&'static str),
    /// The front end's definitions.
    Describe(ww_tape::DescribeError),
    /// The samples of a chunk.
    Samples(ww_tape::SampleError),
    /// The grid of a chunk.
    Series(ww_tape::SeriesError),
    /// The summaries of `iq`.
    Summaries(ww_tape_summary::BuildError),
    /// The writer.
    Write(ww_tape::WriteError<E>),
    /// The piece in memory.
    Mem(ww_tape::MemError),
    /// Reading the piece back.
    Read(ww_tape::reader::ReadError<E>),
}

impl<E: core::fmt::Debug> core::fmt::Display for RfError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Settings(what) => write!(f, "the capture: {what}"),
            Self::Describe(e) => write!(f, "the front end's definitions: {e:?}"),
            Self::Samples(e) => write!(f, "the samples of iq: {e:?}"),
            Self::Series(e) => write!(f, "the grid of iq: {e:?}"),
            Self::Summaries(e) => write!(f, "the summaries of iq: {e:?}"),
            Self::Write(e) => write!(f, "writing the capture: {e:?}"),
            Self::Mem(e) => write!(f, "the piece in memory: {e:?}"),
            Self::Read(e) => write!(f, "reading the capture: {e:?}"),
        }
    }
}

impl<E: core::fmt::Debug> core::error::Error for RfError<E> {}

impl<E> From<ww_tape::DescribeError> for RfError<E> {
    fn from(e: ww_tape::DescribeError) -> Self {
        Self::Describe(e)
    }
}

impl<E> From<ww_tape::SampleError> for RfError<E> {
    fn from(e: ww_tape::SampleError) -> Self {
        Self::Samples(e)
    }
}

impl<E> From<ww_tape::SeriesError> for RfError<E> {
    fn from(e: ww_tape::SeriesError) -> Self {
        Self::Series(e)
    }
}

impl<E> From<ww_tape_summary::BuildError> for RfError<E> {
    fn from(e: ww_tape_summary::BuildError) -> Self {
        Self::Summaries(e)
    }
}

impl<E> From<ww_tape::WriteError<E>> for RfError<E> {
    fn from(e: ww_tape::WriteError<E>) -> Self {
        Self::Write(e)
    }
}

impl<E> From<ww_tape::reader::ReadError<E>> for RfError<E> {
    fn from(e: ww_tape::reader::ReadError<E>) -> Self {
        Self::Read(e)
    }
}
