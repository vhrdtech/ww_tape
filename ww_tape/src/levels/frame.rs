//! The frame of a levels chunk: what each signal is where the chunk starts ([super]).

use alloc::vec;
use alloc::vec::Vec;

use super::{Alphabet, BankShape, LevelSet, LevelsError, Planes, SignalWidth, Strength, bits};
use crate::lz4::{self, Lz4Error};
use crate::{BoundError, Codec, FromFile};

/// The planes byte's bit for levels not known.
const UNKNOWN: u8 = 1 << 4;

/// Why a frame can't be read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameError {
    /// The column is in another codec than RAW or LZ4.
    Codec(Codec),
    /// The lz4 block is damaged.
    Lz4(Lz4Error),
    /// The column decodes to more bytes than a frame of the bank takes.
    TooLong(BoundError),
    /// Another length than the bank's frame has.
    Length,
    /// A bit no frame sets: in its first byte, past the last wire or signal, or a wire of a signal not known.
    Bits,
    /// The levels of signal `signal` are none it takes.
    Levels { signal: u32, error: LevelsError },
    /// Signal `signal` holds a level its alphabet hasn't.
    Alphabet { signal: u32 },
}

impl core::fmt::Display for FrameError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Codec(c) => write!(f, "a frame in codec {}", c.0),
            Self::Lz4(e) => write!(f, "{e}"),
            Self::TooLong(e) => write!(f, "{e}"),
            Self::Length => write!(f, "a frame of another length than the bank's"),
            Self::Bits => write!(f, "a bit no frame of the bank sets"),
            Self::Levels { signal, error } => write!(f, "signal {signal}: {error}"),
            Self::Alphabet { signal } => {
                write!(f, "signal {signal}: a level its alphabet hasn't")
            }
        }
    }
}

impl core::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Lz4(e) => Some(e),
            Self::TooLong(e) => Some(e),
            Self::Levels { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// The bytes of a RAW or LZ4 column, at most `max` decoded.
pub(super) fn plain<'a>(
    codec: Codec,
    column: &'a [u8],
    max: usize,
    out: &'a mut Vec<u8>,
) -> Result<&'a [u8], FrameError> {
    match codec {
        Codec::RAW => {
            FromFile::new(super::write::wide(column.len()))
                .at_most(max)
                .map_err(FrameError::TooLong)?;
            Ok(column)
        }
        Codec::LZ4 => {
            let len = lz4::lz4_decoded_len(column).map_err(FrameError::Lz4)?;
            let len = FromFile::new(super::write::wide(len))
                .at_most(max)
                .map_err(FrameError::TooLong)?;
            out.clear();
            out.resize(len, 0);
            lz4::lz4_decode(column, out).map_err(FrameError::Lz4)?;
            Ok(out)
        }
        other => Err(FrameError::Codec(other)),
    }
}

/// The level of every signal of a bank at one tick, a bit per wire and plane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Value, other, weak, special; empty for a plane that is all 0
    planes: [Vec<u8>; 4],
    /// A bit per signal; empty where every level is known
    unknown: Vec<u8>,
}

/// One signal's level read from a [Frame], in words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelBuf {
    planes: [Vec<u64>; 4],
}

impl LevelBuf {
    /// The level; the planes `other` and strength are always given.
    pub fn planes(&self) -> Planes<'_> {
        let [value, other, weak, special] = &self.planes;
        Planes {
            value,
            other: Some(other),
            strength: Some(Strength { weak, special }),
        }
    }

    /// Take `level`, of `words` words a plane; a plane not given is 0.
    pub(super) fn set(&mut self, level: Planes<'_>, words: usize) {
        for (to, from) in self.planes.iter_mut().zip(level.by_number()) {
            to.clear();
            to.extend_from_slice(from.unwrap_or_default());
            to.resize(words, 0);
        }
    }
}

impl Frame {
    /// A frame that knows no level.
    pub fn unknown(shape: &BankShape) -> Self {
        let mut frame = Self {
            planes: [const { Vec::new() }; 4],
            unknown: vec![0; shape.signals.len().div_ceil(8)],
        };
        for i in 0..shape.signals.len() {
            bits::set(&mut frame.unknown, i, 1);
        }
        frame
    }

    /// Whether the level of signal `signal` is known; false past the last.
    pub fn is_known(&self, shape: &BankShape, signal: u32) -> bool {
        let i = crate::chunk::u32_len(signal);
        i < shape.signals.len() && bits::get(&self.unknown, i, 1) == 0
    }

    /// Read the level of signal `signal` into `out`; false, `out` as it was, where it isn't known.
    pub fn level(&self, shape: &BankShape, signal: u32, out: &mut LevelBuf) -> bool {
        let i = crate::chunk::u32_len(signal);
        let (Some(s), Some(start), true) = (
            shape.signal(signal),
            shape.start(i),
            self.is_known(shape, signal),
        ) else {
            return false;
        };
        for (words, plane) in out.planes.iter_mut().zip(&self.planes) {
            words.clear();
            words.extend(words_at(plane, start, s.width));
        }
        true
    }

    /// Set the level of signal `signal`, whose wires are 0 and which is not known so far.
    pub(super) fn put(&mut self, shape: &BankShape, signal: usize, level: Planes<'_>) {
        let (Some(start), Some(s)) = (shape.start(signal), shape.signals.get(signal)) else {
            return;
        };
        for (plane, words) in self.planes.iter_mut().zip(level.by_number()) {
            let Some(words) = words.filter(|w| w.iter().any(|w| *w != 0)) else {
                continue;
            };
            if plane.is_empty() {
                plane.resize(shape.wires().div_ceil(8), 0);
            }
            for (at, w) in (start..)
                .step_by(64)
                .zip(words.iter().take(s.width.words()))
            {
                bits::set(plane, at, *w);
            }
        }
        if let Some(b) = self.unknown.get_mut(signal / 8) {
            *b &= !(1u8 << (signal % 8));
        }
    }

    /// The frame's bytes.
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        out.push(0);
        let mut head = 0u8;
        for (bit, plane) in [1u8, 2, 4, 8].into_iter().zip(&self.planes) {
            if plane.iter().any(|b| *b != 0) {
                head |= bit;
                out.extend_from_slice(plane);
            }
        }
        if self.unknown.iter().any(|b| *b != 0) {
            head |= UNKNOWN;
            out.extend_from_slice(&self.unknown);
        }
        if let Some(h) = out.first_mut() {
            *h = head;
        }
    }

    /// Read the frame column of a chunk of a bank of `shape`, every level checked.
    pub fn read(codec: Codec, column: &[u8], shape: &BankShape) -> Result<Self, FrameError> {
        let plane_len = shape.wires().div_ceil(8);
        let known_len = shape.signals.len().div_ceil(8);
        let max = plane_len
            .saturating_mul(4)
            .saturating_add(known_len)
            .saturating_add(1);
        let mut buf = Vec::new();
        let bytes = plain(codec, column, max, &mut buf)?;
        let (head, mut rest) = bytes.split_first().ok_or(FrameError::Length)?;
        if head >> 5 != 0 {
            return Err(FrameError::Bits);
        }
        let mut frame = Self {
            planes: [const { Vec::new() }; 4],
            unknown: Vec::new(),
        };
        let parts = frame
            .planes
            .iter_mut()
            .map(|p| (p, shape.wires()))
            .chain([(&mut frame.unknown, shape.signals.len())]);
        for ((part, bits_len), bit) in parts.zip([1u8, 2, 4, 8, UNKNOWN]) {
            if head & bit == 0 {
                continue;
            }
            let (own, after) = rest
                .split_at_checked(bits_len.div_ceil(8))
                .ok_or(FrameError::Length)?;
            let past = bits_len.next_multiple_of(8).saturating_sub(bits_len);
            if bits::get(own, bits_len, past) != 0 {
                return Err(FrameError::Bits);
            }
            part.extend_from_slice(own);
            rest = after;
        }
        if !rest.is_empty() {
            return Err(FrameError::Length);
        }
        frame.check(shape)?;
        Ok(frame)
    }

    /// Every level is one its signal takes, and a signal not known holds 0.
    fn check(&self, shape: &BankShape) -> Result<(), FrameError> {
        let [value, other, weak, special] = &self.planes;
        let plain = other.is_empty() && weak.is_empty() && special.is_empty();
        if plain && (self.unknown.is_empty() || value.is_empty()) {
            return Ok(());
        }
        let mut level = LevelBuf::default();
        for (i, (s, start)) in (0u32..).zip(shape.signals.iter().zip(&shape.starts)) {
            for (words, plane) in level.planes.iter_mut().zip(&self.planes) {
                words.clear();
                words.extend(words_at(plane, *start, s.width));
            }
            let seen = level
                .planes()
                .check(s.width)
                .map_err(|error| FrameError::Levels { signal: i, error })?;
            if !seen.is_within(s.alphabet.levels()) {
                return Err(FrameError::Alphabet { signal: i });
            }
            let zero = LevelSet::from_bits(1) == Some(seen);
            if !zero && !self.is_known(shape, i) {
                return Err(FrameError::Bits);
            }
        }
        Ok(())
    }
}

/// The words of a signal of `width` whose wires start at bit `start` of `plane`.
fn words_at(plane: &[u8], start: usize, width: SignalWidth) -> impl Iterator<Item = u64> + '_ {
    let wires = width.wires();
    (0..wires).step_by(64).map(move |w| {
        let n = wires.saturating_sub(w).min(64);
        bits::get(plane, start.saturating_add(w), n)
    })
}

/// The levels in force of every signal, as words: what a builder's next frame says.
#[derive(Clone, Debug)]
pub(super) struct Now {
    /// The planes of each signal's alphabet, one signal after another
    words: Vec<u64>,
    /// Where each signal's words start, and whether its level is known
    places: Vec<(usize, bool)>,
}

impl Now {
    pub(super) fn new(shape: &BankShape) -> Self {
        let mut at = 0usize;
        let places = shape
            .signals
            .iter()
            .map(|s| {
                let here = at;
                let words = s.width.words().saturating_mul(s.alphabet.planes());
                at = at.saturating_add(words);
                (here, false)
            })
            .collect();
        Self {
            words: vec![0; at],
            places,
        }
    }

    /// The level of signal `signal`; None where it isn't known.
    pub(super) fn level(&self, shape: &BankShape, signal: usize) -> Option<Planes<'_>> {
        let (at, known) = *self.places.get(signal)?;
        let s = shape.signals.get(signal).filter(|_| known)?;
        let words = s.width.words();
        let mut planes = self.words.get(at..)?.chunks(words);
        let value = planes.next()?;
        Some(Planes {
            value,
            other: match s.alphabet {
                Alphabet::Two => None,
                _ => Some(planes.next()?),
            },
            strength: match s.alphabet {
                Alphabet::Nine => Some(Strength {
                    weak: planes.next()?,
                    special: planes.next()?,
                }),
                _ => None,
            },
        })
    }

    /// Set the level of signal `signal`; None says it isn't known.
    pub(super) fn set(&mut self, shape: &BankShape, signal: usize, level: Option<Planes<'_>>) {
        let (Some((at, known)), Some(s)) = (self.places.get_mut(signal), shape.signals.get(signal))
        else {
            return;
        };
        *known = level.is_some();
        let words = s.width.words();
        let (Some(level), Some(to)) = (level, self.words.get_mut(*at..)) else {
            return;
        };
        let planes = level.by_number().into_iter().take(s.alphabet.planes());
        for (to, from) in to.chunks_mut(words).zip(planes) {
            match from {
                Some(from) if from.len() == to.len() => to.copy_from_slice(from),
                _ => to.fill(0),
            }
        }
    }

    /// The frame of the levels in force.
    pub(super) fn frame(&self, shape: &BankShape) -> Frame {
        let mut frame = Frame::unknown(shape);
        for i in 0..shape.signals.len() {
            if let Some(level) = self.level(shape, i) {
                frame.put(shape, i, level);
            }
        }
        frame
    }
}
