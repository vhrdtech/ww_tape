//! Levels chunks: the changes of a bank of digital signals, each of two, four or nine levels.
//!
//! A levels track holds a **bank**: a list of signals of 1 to 65,535 wires each ([BankShape]), fixed by the track's
//! definition. A chunk ([BlockKind::Levels](crate::BlockKind::Levels), kind 18) holds what every signal is where the
//! chunk starts and each change after that. It has the head of a chunk block ([chunk](crate::chunk)):
//!
//! ```text
//!  12 u32  header count: changes in the chunk, 0 where no signal changed
//!  48 u64  first item: changes of the track before the chunk
//!  56 i64  first tick, the start: the tick the chunk's frame says the levels at
//!  64 i64  last tick: the tick of the last change; the start in a chunk without one
//!  72 i64  latest end, the end: every change before it is in this chunk or one before. The levels hold up to there
//!  82  u8  0
//!  83  u8  0
//!  columns: LEVEL_FRAME, LEVEL_DIRECTORY, LEVEL_STRETCHES
//! ```
//!
//! A chunk that starts where the one before ends goes on from it. Ticks between a chunk's end and the next one's
//! start are a gap of every signal. Two changes of one signal may be at one tick, also in two chunks: the later one
//! is in force.
//!
//! The columns are one each, in this order, so the first two lie at the front of the payload. A reader passes over
//! columns after them that it doesn't know:
//!
//! ```text
//! frame       kind 12, RAW or LZ4: the level of each signal at the start, before any change of the chunk
//!   u8    bits 0..4: the planes held (value, other, weak, special), bit 4: some levels are not known; the rest 0
//!   per plane held: a bit per wire of the bank, signal after signal, LSB first, the last byte filled with 0
//!   with bit 4: a bit per signal, 1 where its level is not known; its wires are 0 in every plane
//! directory   kind 13, RAW or LZ4: the stretches by signal, those of one signal by time
//!   u32   the bank's check: CRC-32C of each signal's width (u16) and levels (u8: 2, 4 or 9)
//!   uvar  step: the ticks one unit of the times below stands for, 1 and up
//!   uvar  n stretches
//!   n × uvar  signal, less that of the stretch before; the first as it is
//!   n × uvar  changes, at most STRETCH_CHANGES_MAX; 0 for a gap
//!   n × uvar  first change, in steps after the last change of the signal's stretch before, or after the start
//!   n × uvar  last change, in steps after the first
//!   n × uvar  levels seen, bit c for the level of code c; 0 for a gap
//!   n × uvar  place: 2 × length for bytes of its own, right after those of the stretch before with its own;
//!             2 × k + 1 for the bytes of the stretch k + 1 back among those with their own;
//!             for a gap its cause, one byte (GapCause): 0 not known, 1 not recorded, 2 lost, 3 dropped, others kept
//! stretches   kind 14, LEVEL_STRETCHES: the stretches' own bytes back to back (ww_tape_codecs::levels::stretch)
//! ```
//!
//! **Gaps.** A stretch of no changes says that its signal is not known from its first tick on. The signal's next
//! stretch ends the gap, or the chunk's end does where the next chunk's frame knows the level. The first change after
//! a level that is not known says what the level is. It is no edge.
//!
//! A gap of all signals between two chunks has no cause.
//!
//! **Shared bytes.** Stretches with the same bytes, of one signal or of several, are stored once: a clock that many
//! signals follow takes the room of one. What the stretches of a chunk unpack to is bounded all the same
//! ([LEVELS_COST_MAX]), shared bytes counted for each stretch that names them.
//!
//! **Damage.** The directory is needed for every signal: a chunk whose directory is damaged reads as a gap. A stretch
//! says its own levels without the frame. So one in a damaged segment is a gap of its signal from its first change to
//! the first change of the next one, or to the chunk's end. Damage in shared bytes takes them from every signal that
//! names them, and [LevelsChunk::lost] names each. With the frame damaged alone, a signal is not known from the
//! chunk's start to its first change, unless the chunk before is whole and ends where this one starts. The frame has no
//! second copy: it lies in one segment with the start of the directory, so damage there mostly takes both.

mod bits;
mod directory;
mod frame;
mod read;
mod summary;
#[cfg(test)]
mod tests;
mod track;
mod write;

use alloc::vec::Vec;

pub use crate::bank::{BANK_SIGNALS_MAX, BANK_WIRES_MAX, BankError};
use crate::bank::{LevelsDef, SignalLevels};
pub use directory::{Directory, DirectoryError, GapCause, StretchEntry};
pub use frame::{Frame, FrameError, LevelBuf};
pub use read::{LevelsChunk, LevelsReadError};
pub use summary::{
    LevelsSummaries, LevelsSummary, LevelsSummaryError, SUMMARY_CHUNKS, SUMMARY_LEVEL_MAX,
    SignalSummary,
};
pub use track::{
    LevelAt, LevelsDamage, LevelsLost, LevelsPart, LevelsReader, LevelsStep, LevelsTrackError,
    LevelsWriteError, LevelsWriter, UpTo, bank_of,
};
pub use write::{LevelsChunkBuilder, LevelsColumns, LevelsPushError};
pub use ww_tape_codecs::levels::{
    Alphabet, LevelSet, LevelsError, Planes, SIGNAL_WIDTH_MAX, STRETCH_BITS_MAX,
    STRETCH_CHANGES_MAX, SignalWidth, Strength, StretchBuf, stretch,
};

/// Most changes of one levels chunk a reader takes; a writer closes one at
/// [LEVELS_CHANGES_DEFAULT] unless told otherwise.
pub const LEVELS_CHANGES_MAX: u32 = 4 << 20;
/// The changes a writer closes a levels chunk at.
pub const LEVELS_CHANGES_DEFAULT: u32 = 1 << 20;
/// Most stretches of one levels chunk, gaps included.
pub const LEVELS_STRETCHES_MAX: usize = 1 << 20;

/// Most bytes the stretches of a chunk unpack to: a writer keeps to it, a reader refuses more.
///
/// A change counts 10 for its tick and the bytes of the signal's wires for each plane of its alphabet, a stretch or gap
/// the most its directory entry takes. No form is longer, so a chunk with the longest frame still fits a block.
pub const LEVELS_COST_MAX: usize = 48 << 20;
/// Most bytes of a tick in a stretch.
const TICK_COST: usize = 10;

/// What one change of `s` counts of [LEVELS_COST_MAX].
fn cost(s: Signal) -> usize {
    s.width
        .bytes()
        .saturating_mul(s.alphabet.planes())
        .saturating_add(TICK_COST)
}

/// One signal of a bank.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub width: SignalWidth,
    pub alphabet: Alphabet,
}

/// The signals of a bank: their widths and levels, numbered from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BankShape {
    signals: Vec<Signal>,
    /// The bank's wires before each signal, then all of them
    starts: Vec<usize>,
    check: u32,
}

impl BankShape {
    /// The bank of `signals`, in their order.
    pub fn new(signals: impl IntoIterator<Item = Signal>) -> Result<Self, BankError> {
        let mut shape = Self {
            signals: Vec::new(),
            starts: Vec::new(),
            check: 0,
        };
        let mut wires = 0usize;
        let mut check = crate::CRC.digest();
        for s in signals {
            if shape.signals.len() == BANK_SIGNALS_MAX {
                return Err(BankError::Signals);
            }
            shape.starts.push(wires);
            wires = wires.saturating_add(s.width.wires());
            if wires > BANK_WIRES_MAX {
                return Err(BankError::Wires);
            }
            let [low, high] = s.width.get().to_le_bytes();
            check.update(&[low, high, s.alphabet.count()]);
            shape.signals.push(s);
        }
        if shape.signals.is_empty() {
            return Err(BankError::Signals);
        }
        shape.starts.push(wires);
        shape.check = check.finalize();
        Ok(shape)
    }

    /// The bank of a levels track's definition, checked ([LevelsDef::check]).
    pub fn of(def: &LevelsDef<'_>) -> Result<Self, BankError> {
        def.check()?;
        let mut signals = Vec::with_capacity(def.signals.len());
        for (signal, s) in (0u32..).zip(def.signals.iter()) {
            let s = s.map_err(BankError::Bytes)?;
            signals.push(Signal {
                width: SignalWidth::new(s.width.0).ok_or(BankError::Width { signal })?,
                alphabet: match s.levels {
                    SignalLevels::Two => Alphabet::Two,
                    SignalLevels::Four => Alphabet::Four,
                    SignalLevels::Nine => Alphabet::Nine,
                    SignalLevels::Unknown(_) => return Err(BankError::Levels { signal }),
                },
            });
        }
        Self::new(signals)
    }

    /// The signals by number.
    pub fn signals(&self) -> &[Signal] {
        &self.signals
    }

    /// Signal `number`; None past the last.
    pub fn signal(&self, number: u32) -> Option<Signal> {
        self.signals.get(crate::chunk::u32_len(number)).copied()
    }

    /// A number that tells this bank from one of other signals, held by each chunk and summary of it.
    ///
    /// A definition put again with other signals so never has an older chunk misread: the chunk is refused.
    pub fn check(&self) -> u32 {
        self.check
    }

    /// The wires of all signals together.
    pub fn wires(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    /// The bank's wires before signal `number`.
    fn start(&self, number: usize) -> Option<usize> {
        self.starts.get(number).copied()
    }
}
