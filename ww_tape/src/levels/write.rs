//! Writing a levels chunk: changes of any signal pushed in, stretches coded as they fill.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use ww_tape_codecs::levels::{StretchEncoder, stretch::StretchError};
use ww_tape_codecs::varint::uvar_len;

use super::directory::{self, Directory, ENTRY_LEN_MAX, Row, Totals};
use super::frame::Now;
use super::{
    BankShape, GapCause, LEVELS_CHANGES_MAX, LEVELS_COST_MAX, LEVELS_STRETCHES_MAX, LevelSet,
    LevelsError, LevelsReadError, Planes, Signal, Strength, cost,
};
use crate::chunk::u32_len;
use crate::{
    BlockKind, ChunkHead, Codec, ColumnKind, ColumnSpec, EndMode, ItemNum, TileCoords, TrackId,
    TrackNum, lz4,
};

/// `n` as a u64.
pub(super) fn wide(n: usize) -> u64 {
    crate::chunk::len_u64(n)
}

/// Why changes are not taken; none of them is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LevelsPushError {
    /// The bank has no signal of this number.
    Signal(u32),
    /// A tick before the signal's last change or gap, or before the chunk's start.
    Order { at: i64, after: i64 },
    /// The ticks given fall.
    Falling,
    /// The levels are none the signal takes, or not one per tick.
    Levels(LevelsError),
    /// A level the signal's alphabet hasn't: an X on a signal of two levels.
    Alphabet,
    /// The chunk holds no more: finish it first.
    Full,
}

impl core::fmt::Display for LevelsPushError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Signal(s) => write!(f, "no signal {s} in the bank"),
            Self::Order { at, after } => write!(f, "a change at tick {at}, before tick {after}"),
            Self::Falling => write!(f, "changes whose ticks fall"),
            Self::Levels(e) => write!(f, "{e}"),
            Self::Alphabet => write!(f, "a level the signal's alphabet hasn't"),
            Self::Full => write!(f, "the chunk is full"),
        }
    }
}

impl core::error::Error for LevelsPushError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Levels(e) => Some(e),
            _ => None,
        }
    }
}

/// The changes of one signal not coded yet, and where it is.
#[derive(Default, Debug)]
struct Open {
    ticks: Vec<i64>,
    planes: [Vec<u64>; 4],
    /// The tick of the signal's last change or gap in the chunk
    last: i64,
}

/// A stretch coded, its bytes in the arena; a gap has none.
#[derive(Copy, Clone, Debug)]
struct Coded {
    signal: u32,
    changes: u32,
    first: i64,
    last: i64,
    seen: LevelSet,
    /// Why the signal isn't known, for a gap
    cause: GapCause,
    at: usize,
    len: usize,
}

/// No slot: the signal didn't change in the open chunk.
const NO_SLOT: u32 = u32::MAX;

/// The open chunk of a levels track, and the levels in force across chunks.
///
/// Changes of one signal come in order of time, those of two signals in any order. [Self::finish] ends the chunk at a
/// tick and starts the next one there, so by then every change up to that tick must be in.
///
/// Its heap is bounded: the levels in force (the bank's wires), at most [LEVELS_COST_MAX] of coded stretches, and at
/// most a stretch of plain changes a signal, none past the changes the chunk takes.
#[derive(Debug)]
pub struct LevelsChunkBuilder {
    shape: Arc<BankShape>,
    now: Now,
    /// The frame's bytes, made where the chunk starts
    frame: Vec<u8>,
    start: i64,
    /// The latest tick of a change
    last: i64,
    changes: u32,
    changes_max: u32,
    cost: usize,
    /// Each signal's slot in `open`, [NO_SLOT] for none
    slots: Vec<u32>,
    /// The first `used` are signals of this chunk; the rest keep their buffers for the next
    open: Vec<Open>,
    used: Vec<u32>,
    coded: Vec<Coded>,
    arena: Vec<u8>,
    encoder: StretchEncoder,
}

/// The columns of one levels chunk and what its head says, for [write_chunk](crate::chunk::write_chunk) or the
/// writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelsColumns {
    pub changes: u32,
    pub start: i64,
    pub last: i64,
    pub end: i64,
    frame: (Codec, Vec<u8>),
    directory: (Codec, Vec<u8>),
    stretches: Vec<u8>,
}

impl LevelsColumns {
    /// The head of the chunk as chunk of `track`, after `first_item` changes of the track.
    pub fn head(&self, track_id: TrackId, track: TrackNum, first_item: ItemNum) -> ChunkHead {
        ChunkHead {
            kind: BlockKind::Levels,
            track_id,
            track_number: track,
            first_item,
            count: self.changes,
            first_tick: self.start,
            last_tick: self.last,
            latest_end: self.end,
            time_mode: 0,
            end_mode: EndMode::Absent,
            grid: None,
            tile: TileCoords::NONE,
            level: 0,
        }
    }

    /// The directory read back, of a chunk of a bank of `shape`.
    pub(super) fn directory(&self, shape: &BankShape) -> Result<Directory, LevelsReadError> {
        let totals = Totals {
            start: self.start,
            last: self.last,
            end: self.end,
            changes: self.changes,
            bytes: self.stretches.len(),
        };
        let (codec, bytes) = &self.directory;
        Directory::read(*codec, bytes, shape, totals).map_err(LevelsReadError::Directory)
    }

    /// The columns with their bytes, in the chunk's order.
    pub fn columns(&self) -> [(ColumnSpec, &[u8]); 3] {
        let column = |kind, codec, bytes: &'_ [u8]| ColumnSpec {
            kind,
            codec,
            param: 0,
            len: bytes.len(),
        };
        let (frame_codec, frame) = &self.frame;
        let (directory_codec, directory) = &self.directory;
        [
            (column(ColumnKind::LEVEL_FRAME, *frame_codec, frame), frame),
            (
                column(ColumnKind::LEVEL_DIRECTORY, *directory_codec, directory),
                directory,
            ),
            (
                column(
                    ColumnKind::LEVEL_STRETCHES,
                    Codec::LEVEL_STRETCHES,
                    &self.stretches,
                ),
                &self.stretches,
            ),
        ]
    }
}

/// `bytes` as an lz4 column where that is smaller.
pub(super) fn smaller(bytes: Vec<u8>) -> (Codec, Vec<u8>) {
    let mut out = vec![0; lz4::lz4_max_len(bytes.len())];
    match lz4::lz4_encode(&bytes, &mut out) {
        Ok(n) if n < bytes.len() => {
            out.truncate(n);
            (Codec::LZ4, out)
        }
        _ => (Codec::RAW, bytes),
    }
}

impl LevelsChunkBuilder {
    /// A builder whose first chunk starts at tick `start`, no level known yet: [Self::set_start] says them.
    ///
    /// A chunk is full at `changes_max` changes, at most [LEVELS_CHANGES_MAX].
    pub fn new(shape: Arc<BankShape>, start: i64, changes_max: u32) -> Self {
        let mut b = Self {
            now: Now::new(&shape),
            slots: vec![NO_SLOT; shape.signals().len()],
            shape,
            frame: Vec::new(),
            start,
            last: start,
            changes: 0,
            changes_max: changes_max.clamp(1, LEVELS_CHANGES_MAX),
            cost: 0,
            open: Vec::new(),
            used: Vec::new(),
            coded: Vec::new(),
            arena: Vec::new(),
            encoder: StretchEncoder::default(),
        };
        b.begin(start);
        b
    }

    /// The bank's signals.
    pub fn shape(&self) -> &BankShape {
        &self.shape
    }

    /// The tick the open chunk starts at.
    pub fn start_tick(&self) -> i64 {
        self.start
    }

    /// Changes in the open chunk.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    /// Whether the open chunk is due to be finished: it holds the changes it was made for, or little room is left.
    pub fn is_full(&self) -> bool {
        self.changes >= self.changes_max
            || self.cost >= LEVELS_COST_MAX / 2
            || self.coded.len().saturating_add(self.used.len()) >= LEVELS_STRETCHES_MAX / 2
    }

    /// Say the level of signal `signal` at the chunk's start, before any change or gap in the chunk.
    pub fn set_start(&mut self, signal: u32, level: Planes<'_>) -> Result<(), LevelsPushError> {
        let i = u32_len(signal);
        let s = self.shape.signal(signal);
        let s = s.ok_or(LevelsPushError::Signal(signal))?;
        check(s, 1, level)?;
        if !self.used.is_empty() {
            return Err(LevelsPushError::Order {
                at: self.start,
                after: self.start,
            });
        }
        self.now.set(&self.shape, i, Some(level));
        self.frame.clear();
        Ok(())
    }

    /// Take the changes of signal `signal` at `ticks` to `levels`; returns how many are changes.
    ///
    /// A level equal to the one in force is none and is left out, but after a gap or before any level is known: there
    /// it says what the level is.
    pub fn push(
        &mut self,
        signal: u32,
        ticks: &[i64],
        levels: Planes<'_>,
    ) -> Result<u32, LevelsPushError> {
        let s = self.shape.signal(signal);
        let s = s.ok_or(LevelsPushError::Signal(signal))?;
        let Some(first) = ticks.first() else {
            return Ok(0);
        };
        self.in_order(signal, *first)?;
        if !ticks.is_sorted() {
            return Err(LevelsPushError::Falling);
        }
        check(s, ticks.len(), levels)?;
        self.has_room(s, ticks.len())?;
        self.frame_made();
        let i = u32_len(signal);
        let words = s.width.words();
        let mut taken = 0u32;
        for (k, tick) in ticks.iter().enumerate() {
            let Some(level) = levels.part(k, 1, words) else {
                break;
            };
            let same = self
                .now
                .level(&self.shape, i)
                .is_some_and(|now| equal(now, level));
            if same {
                continue;
            }
            self.now.set(&self.shape, i, Some(level));
            self.add(s, signal, *tick, level);
            taken = taken.saturating_add(1);
        }
        Ok(taken)
    }

    /// Say that signal `signal` is not known from tick `from` on, until its next change, and why.
    pub fn gap(&mut self, signal: u32, from: i64, cause: GapCause) -> Result<(), LevelsPushError> {
        let i = u32_len(signal);
        let s = self.shape.signal(signal);
        let s = s.ok_or(LevelsPushError::Signal(signal))?;
        self.in_order(signal, from)?;
        if self.now.level(&self.shape, i).is_none() {
            return Ok(());
        }
        self.has_room(s, 0)?;
        self.frame_made();
        let slot = self.slot(signal);
        self.code(signal, s, slot);
        self.coded.push(Coded {
            signal,
            changes: 0,
            first: from,
            last: from,
            seen: LevelSet::EMPTY,
            cause,
            at: 0,
            len: 0,
        });
        // the gap's entry, and that of the stretch the next change starts
        self.cost = self.cost.saturating_add(ENTRY_LEN_MAX * 2);
        if let Some(o) = self.open.get_mut(slot) {
            o.last = from;
        }
        self.now.set(&self.shape, i, None);
        Ok(())
    }

    /// End the chunk at tick `end` and start the next one there: every change before `end` is in.
    ///
    /// Changes at `end` itself may be in this chunk, the next one or both, so a chunk that is full in the middle of an
    /// instant ends there. The last chunk of a recording ends past its last tick, or that tick counts as not known yet.
    ///
    /// Refused for an end before the latest change or gap.
    pub fn finish(&mut self, end: i64) -> Result<LevelsColumns, LevelsPushError> {
        let latest = self
            .open
            .iter()
            .take(self.used.len())
            .map(|o| o.last)
            .fold(self.last, i64::max);
        if end < latest {
            return Err(LevelsPushError::Order {
                at: end,
                after: latest,
            });
        }
        self.frame_made();
        for slot in 0..self.used.len() {
            if let Some(signal) = self.used.get(slot).copied()
                && let Some(s) = self.shape.signal(signal)
            {
                self.code(signal, s, slot);
            }
        }
        // stable: the stretches of one signal were coded in their order
        self.coded.sort_by_key(|c| c.signal);
        let mut stretches = Vec::with_capacity(self.arena.len());
        let rows = place(&self.coded, &self.arena, &mut stretches);
        let mut directory = Vec::new();
        directory::encode(&rows, self.start, self.shape.check(), &mut directory);
        let columns = LevelsColumns {
            changes: self.changes,
            start: self.start,
            last: self.last,
            end,
            frame: smaller(core::mem::take(&mut self.frame)),
            directory: smaller(directory),
            stretches,
        };
        self.begin(end);
        Ok(columns)
    }

    /// Start a chunk at tick `at`, empty.
    fn begin(&mut self, at: i64) {
        self.start = at;
        self.last = at;
        self.changes = 0;
        self.cost = 0;
        self.coded.clear();
        self.arena.clear();
        self.frame.clear();
        for signal in self.used.drain(..) {
            if let Some(slot) = self.slots.get_mut(u32_len(signal)) {
                *slot = NO_SLOT;
            }
        }
    }

    /// Make the frame before the first change of the chunk alters the levels in force.
    fn frame_made(&mut self) {
        if self.frame.is_empty() {
            self.now.frame(&self.shape).encode(&mut self.frame);
        }
    }

    /// Whether signal `signal` takes something at tick `at`: not before its last change, nor the chunk's start.
    fn in_order(&self, signal: u32, at: i64) -> Result<(), LevelsPushError> {
        let slot = self.slots.get(u32_len(signal)).copied();
        let after = slot
            .and_then(|s| self.open.get(u32_len(s)))
            .map_or(self.start, |o| o.last);
        if at < after {
            return Err(LevelsPushError::Order { at, after });
        }
        Ok(())
    }

    /// Whether `n` more changes of a signal `s` fit the chunk.
    fn has_room(&self, s: Signal, n: usize) -> Result<(), LevelsPushError> {
        let changes = wide(n).saturating_add(u64::from(self.changes));
        // a gap ends a stretch, and the changes after it start one
        let stretches = n
            .checked_div(s.width.stretch_changes_max())
            .unwrap_or(n)
            .saturating_add(3);
        let entries = stretches
            .saturating_add(self.coded.len())
            .saturating_add(self.used.len());
        let cost = cost(s)
            .saturating_mul(n)
            .saturating_add(stretches.saturating_mul(ENTRY_LEN_MAX))
            .saturating_add(self.cost);
        if changes > u64::from(LEVELS_CHANGES_MAX)
            || entries > LEVELS_STRETCHES_MAX
            || cost > LEVELS_COST_MAX
        {
            return Err(LevelsPushError::Full);
        }
        Ok(())
    }

    /// The slot of signal `signal` in the open chunk, made where it has none.
    fn slot(&mut self, signal: u32) -> usize {
        let Some(slot) = self.slots.get_mut(u32_len(signal)) else {
            return usize::MAX;
        };
        if *slot != NO_SLOT {
            return u32_len(*slot);
        }
        let new = self.used.len();
        // at most the bank's signals, BANK_SIGNALS_MAX
        *slot = u32::try_from(new).unwrap_or(NO_SLOT);
        self.used.push(signal);
        if new == self.open.len() {
            self.open.push(Open::default());
        }
        if let Some(o) = self.open.get_mut(new) {
            o.last = self.start;
        }
        self.cost = self.cost.saturating_add(ENTRY_LEN_MAX);
        new
    }

    /// Add one change, checked and with room for it.
    fn add(&mut self, s: Signal, signal: u32, tick: i64, level: Planes<'_>) {
        let slot = self.slot(signal);
        let full = {
            let Some(o) = self.open.get_mut(slot) else {
                return;
            };
            o.ticks.push(tick);
            o.last = tick;
            let planes = level.by_number().into_iter().take(s.alphabet.planes());
            for (to, from) in o.planes.iter_mut().zip(planes) {
                match from {
                    Some(from) => to.extend_from_slice(from),
                    None => to.resize(to.len().saturating_add(s.width.words()), 0),
                }
            }
            o.ticks.len() >= s.width.stretch_changes_max()
        };
        self.last = self.last.max(tick);
        self.changes = self.changes.saturating_add(1);
        self.cost = self.cost.saturating_add(cost(s));
        if full {
            self.code(signal, s, slot);
            self.cost = self.cost.saturating_add(ENTRY_LEN_MAX);
        }
    }

    /// Code the open changes of the signal in `slot` as one stretch, if there are any.
    fn code(&mut self, signal: u32, s: Signal, slot: usize) {
        let Some(o) = self.open.get_mut(slot).filter(|o| !o.ticks.is_empty()) else {
            return;
        };
        let [value, other, weak, special] = &o.planes;
        let levels = Planes {
            value,
            other: (s.alphabet.planes() > 1).then_some(other),
            strength: (s.alphabet.planes() > 2).then_some(Strength { weak, special }),
        };
        let at = self.arena.len();
        let coded: Result<_, StretchError> =
            self.encoder
                .encode(s.width, &o.ticks, levels, &mut self.arena);
        #[expect(
            clippy::expect_used,
            reason = "push checked the order, the levels and the count of what is held; a stretch lost here would be data lost unseen"
        )]
        let coded = coded.expect("the changes held were checked when they came");
        self.coded.push(Coded {
            signal,
            changes: u32::try_from(coded.changes).unwrap_or(u32::MAX),
            first: coded.first,
            last: coded.last,
            seen: coded.seen,
            cause: GapCause::NOT_KNOWN,
            at,
            len: self.arena.len().saturating_sub(at),
        });
        o.ticks.clear();
        o.planes.iter_mut().for_each(Vec::clear);
    }
}

/// Whether `levels` are `n` levels signal `s` takes.
fn check(s: Signal, n: usize, levels: Planes<'_>) -> Result<(), LevelsPushError> {
    let seen = levels.check(s.width).map_err(LevelsPushError::Levels)?;
    if levels.value.len() != n.saturating_mul(s.width.words()) {
        return Err(LevelsPushError::Levels(LevelsError::PlaneLength));
    }
    if seen.is_within(s.alphabet.levels()) {
        Ok(())
    } else {
        Err(LevelsPushError::Alphabet)
    }
}

/// Whether two levels are the same, a plane not given being 0.
fn equal(a: Planes<'_>, b: Planes<'_>) -> bool {
    a.by_number()
        .into_iter()
        .zip(b.by_number())
        .all(|(a, b)| match (a, b) {
            (Some(a), Some(b)) => a == b,
            (Some(p), None) | (None, Some(p)) => p.iter().all(|w| *w == 0),
            (None, None) => true,
        })
}

/// Copy the stretches' bytes from `arena` to `out` in their order, bytes met before named by how far back they are
/// where that is no longer.
fn place(coded: &[Coded], arena: &[u8], out: &mut Vec<u8>) -> Vec<Row> {
    // by length and CRC, the newest stretch with bytes of its own: its number among them and its place in the arena
    let mut met: BTreeMap<(usize, u32), (u64, usize)> = BTreeMap::new();
    let mut own = 0u64;
    coded
        .iter()
        .map(|c| {
            let bytes = |at: usize| arena.get(at..at.saturating_add(c.len));
            let mine = bytes(c.at).unwrap_or_default();
            let plain = wide(c.len) << 1;
            let place = if c.changes == 0 {
                u64::from(c.cause.0)
            } else {
                let key = (c.len, crate::CRC.checksum(mine));
                let back = met
                    .get(&key)
                    .filter(|(_, at)| bytes(*at) == Some(mine))
                    .map(|(number, _)| (own.wrapping_sub(*number).wrapping_sub(1) << 1) | 1)
                    .filter(|b| uvar_len(*b) <= uvar_len(plain).saturating_add(c.len));
                back.unwrap_or_else(|| {
                    met.insert(key, (own, c.at));
                    own = own.saturating_add(1);
                    out.extend_from_slice(mine);
                    plain
                })
            };
            Row {
                signal: c.signal,
                changes: c.changes,
                first: c.first,
                last: c.last,
                seen: c.seen,
                place,
            }
        })
        .collect()
}
