//! A levels track on a tape: its chunks and summaries written through a [TapeWriter], found and read again.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::{ControlFlow, Range};

use super::directory::GapCause;
use super::write::LevelsColumns;
use super::{
    BankError, BankShape, LevelBuf, LevelsChunk, LevelsChunkBuilder, LevelsPushError,
    LevelsReadError, LevelsSummaries, LevelsSummary, LevelsSummaryError, Planes, StretchBuf,
};
use crate::index::IndexEntry;
use crate::piece::OwnerId;
use crate::reader::ByteSource;
use crate::reader::{ReadError, TapeReader};
use crate::sink::TapeSink;
use crate::state::Slot;
use crate::summary::{SummaryError, Tree};
use crate::writer::{Placed, TapeWriter, WriteError};
use crate::{Block, BlockError, BlockKind, Definitions, Describe, TrackId, TrackNum};
use shrink_wrap::prelude::*;

/// Why a levels track can't be written.
#[derive(Debug)]
#[non_exhaustive]
pub enum LevelsWriteError<E> {
    /// Changes refused, or the end of a chunk.
    Push(LevelsPushError),
    /// The track isn't held, or is no levels track.
    NotLevels(TrackNum),
    /// The track's definition makes no bank.
    Bank(BankError),
    /// The writer refused the chunk or a summary, or its sink failed. A chunk not written is kept for the next call.
    Write(WriteError<E>),
    /// The chunk made doesn't read back.
    Chunk(LevelsReadError),
    /// A summary doesn't encode.
    Summary(SummaryError),
}

impl<E: core::fmt::Display + core::fmt::Debug> core::fmt::Display for LevelsWriteError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Push(e) => write!(f, "{e}"),
            Self::NotLevels(t) => write!(f, "track {t} is no levels track"),
            Self::Bank(e) => write!(f, "{e}"),
            Self::Write(e) => write!(f, "{e}"),
            Self::Chunk(e) => write!(f, "{e}"),
            Self::Summary(e) => write!(f, "{e}"),
        }
    }
}

impl<E: core::fmt::Display + core::fmt::Debug> core::error::Error for LevelsWriteError<E> {}

/// The bank of levels track `track` held in `defs`.
pub fn bank_of(defs: &Definitions, track: TrackNum) -> Result<BankShape, BankError> {
    let item = defs.get(&Slot::Track { number: track });
    match item.map(Describe::from_ww_bytes) {
        Some(Ok(Describe::Track(t))) => t.levels().map_or(Err(BankError::Track), BankShape::of),
        Some(Err(e)) => Err(BankError::Bytes(e)),
        _ => Err(BankError::Track),
    }
}

/// Writes a levels track: takes changes into the open chunk, and writes each chunk with the summaries it fills.
///
/// The open chunk is in memory alone, so a crash loses at most it. [Self::builder] takes the changes; the caller calls
/// [Self::end_chunk] when that is full or a second has passed, and [Self::end_piece] before it ends a piece.
#[derive(Debug)]
pub struct LevelsWriter {
    builder: LevelsChunkBuilder,
    track: TrackNum,
    track_id: TrackId,
    summaries: LevelsSummaries,
    /// A chunk made and not written yet: the writer refused it, or its sink failed
    made: Option<LevelsColumns>,
    /// Summaries not written yet
    due: Vec<LevelsSummary>,
}

impl LevelsWriter {
    /// A writer of levels track `track` of `defs` from tick `start` on, no level known yet.
    ///
    /// A chunk is full at `changes_max` changes.
    pub fn new(
        defs: &Definitions,
        track: TrackNum,
        start: i64,
        changes_max: u32,
    ) -> Result<Self, BankError> {
        let shape = Arc::new(bank_of(defs, track)?);
        let (track_id, _) = defs.track_identity(track).ok_or(BankError::Track)?;
        Ok(Self {
            builder: LevelsChunkBuilder::new(shape, start, changes_max),
            track,
            track_id,
            summaries: LevelsSummaries::default(),
            made: None,
            due: Vec::new(),
        })
    }

    /// Go on with piece `piece` as `read` finds it, before the first chunk: its summaries still open, and those a crash
    /// kept from being written, which the next chunk writes.
    ///
    /// Levels are not taken over: a signal is not known until its next change, unless the builder's
    /// [set_start](LevelsChunkBuilder::set_start) says it.
    pub fn go_on<S: ByteSource>(
        &mut self,
        read: &LevelsReader<'_, S>,
        piece: usize,
    ) -> Result<(), LevelsTrackError<S::Error>> {
        (self.summaries, self.due) = read.open_summaries(piece)?;
        Ok(())
    }

    /// The open chunk, which takes the changes.
    pub fn builder(&mut self) -> &mut LevelsChunkBuilder {
        &mut self.builder
    }

    /// End the open chunk at tick `end` and write it to `to`, then the summaries it fills. The next one starts there.
    ///
    /// After an error of the writer the chunk is kept, and the next call writes it first.
    pub fn end_chunk<S: TapeSink>(
        &mut self,
        to: &mut TapeWriter<S>,
        defs: &Definitions,
        end: i64,
    ) -> Result<Placed, LevelsWriteError<S::Error>> {
        self.write_made(to, defs)?;
        self.made = Some(self.builder.finish(end).map_err(LevelsWriteError::Push)?);
        let placed = self.write_made(to, defs)?;
        placed.ok_or(LevelsWriteError::NotLevels(self.track))
    }

    /// Write the summaries still open to `to`, for the end of the piece: before a close or a cut.
    ///
    /// The next chunk starts new ones, so a piece's summaries say nothing of another.
    pub fn end_piece<S: TapeSink>(
        &mut self,
        to: &mut TapeWriter<S>,
        defs: &Definitions,
    ) -> Result<(), LevelsWriteError<S::Error>> {
        self.write_made(to, defs)?;
        self.due.extend(self.summaries.finish());
        self.write_due(to, defs)
    }

    /// Write the chunk made, if there is one, and the summaries due.
    fn write_made<S: TapeSink>(
        &mut self,
        to: &mut TapeWriter<S>,
        defs: &Definitions,
    ) -> Result<Option<Placed>, LevelsWriteError<S::Error>> {
        let mut placed = None;
        if let Some(made) = &self.made {
            let head = made.head(self.track_id, self.track, to.next_item(defs, self.track));
            let directory = made
                .directory(self.builder.shape())
                .map_err(LevelsWriteError::Chunk)?;
            placed = Some(
                to.write_chunk(defs, &head, &made.columns())
                    .map_err(LevelsWriteError::Write)?,
            );
            self.due.extend(self.summaries.add(&head, &directory));
            self.made = None;
        }
        self.write_due(to, defs)?;
        Ok(placed)
    }

    fn write_due<S: TapeSink>(
        &mut self,
        to: &mut TapeWriter<S>,
        defs: &Definitions,
    ) -> Result<(), LevelsWriteError<S::Error>> {
        while let Some(s) = self.due.first() {
            let check = self.builder.shape().check();
            let block = s
                .block(to.next_id(), self.track_id, self.track, check)
                .map_err(LevelsWriteError::Summary)?;
            to.defer_block(defs, block)
                .map_err(LevelsWriteError::Write)?;
            self.due.remove(0);
        }
        Ok(())
    }
}

/// Why a levels track can't be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum LevelsTrackError<E> {
    /// The tape doesn't read.
    Read(ReadError<E>),
    /// No definition of the track reads in piece `piece`, or it makes no bank.
    Bank { piece: usize, error: BankError },
    /// Piece `piece` defines another bank for the track than the piece before.
    OtherBank { piece: usize },
    /// The levels chunk at `offset` doesn't read.
    Chunk { offset: u64, error: LevelsReadError },
    /// The levels summary at `offset` doesn't read.
    Summary {
        offset: u64,
        error: LevelsSummaryError,
    },
    /// The track has no chunk or summary of this number.
    NoPart(usize),
}

impl<E: core::fmt::Debug> core::fmt::Display for LevelsTrackError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "{e}"),
            Self::Bank { piece, error } => write!(f, "piece {piece}: {error}"),
            Self::OtherBank { piece } => write!(
                f,
                "piece {piece} defines another bank than the piece before"
            ),
            Self::Chunk { offset, error } => write!(f, "levels chunk at byte {offset}: {error}"),
            Self::Summary { offset, error } => {
                write!(f, "levels summary at byte {offset}: {error}")
            }
            Self::NoPart(n) => write!(f, "the track has no part {n}"),
        }
    }
}

impl<E: core::fmt::Debug> core::error::Error for LevelsTrackError<E> {}

impl<E> From<ReadError<E>> for LevelsTrackError<E> {
    fn from(e: ReadError<E>) -> Self {
        Self::Read(e)
    }
}

/// A block of a levels track: its piece and its index entry.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LevelsPart {
    pub piece: usize,
    pub entry: IndexEntry,
}

/// A damaged part of a levels track.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LevelsDamage {
    /// The chunk's number in [LevelsReader::chunks].
    pub chunk: usize,
    pub piece: usize,
    /// The chunk's block in the piece.
    pub offset: u64,
    pub what: LevelsLost,
}

/// What of a chunk doesn't read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LevelsLost {
    /// All of it: its head, its directory or its block.
    Chunk,
    /// The levels at its start.
    Frame,
    /// Changes of one signal.
    Stretch {
        signal: u32,
        first: i64,
        last: i64,
        changes: u32,
    },
}

/// What a signal is at a tick.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LevelAt {
    /// It has the level read, since the change at `since`; None: since before the chunk, or a gap ended there.
    Level { since: Option<i64> },
    /// It is not known there, from `from` on.
    Gap { from: i64, cause: GapCause },
    /// The tick is before the track's first chunk.
    Before,
    /// The tick is not known yet: at or past the end of the last chunk.
    NotYet,
}

/// One thing a signal does, in the order of time. Each holds until the next one.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LevelsStep<'a> {
    /// The signal has this level at `at`, before any change there, by a chunk's frame: where the read starts, a gap
    /// ends, or a writer went on after a crash. It is no change.
    Level { at: i64, level: Planes<'a> },
    /// Changes: a level after each tick. The first after a gap says what the level is and is no edge.
    Changes {
        ticks: &'a [i64],
        levels: Planes<'a>,
    },
    /// The signal is not known from `from` to `to`, or to the next step where that comes first.
    Gap { from: i64, to: i64, cause: GapCause },
}

/// Reads a levels track of a tape: its chunks in the order of time over every piece, each found without the others.
pub struct LevelsReader<'r, S: ByteSource> {
    reader: &'r TapeReader<S>,
    shape: Arc<BankShape>,
    /// By start, later in the file later
    chunks: Vec<LevelsPart>,
    summaries: Vec<LevelsPart>,
}

impl<'r, S: ByteSource> LevelsReader<'r, S> {
    /// The track of id `track_id` and owner `owner` on `reader`'s tape: its definition and its blocks' index entries.
    /// No chunk is read.
    pub fn open(
        reader: &'r TapeReader<S>,
        track_id: TrackId,
        owner: OwnerId,
    ) -> Result<Self, LevelsTrackError<S::Error>> {
        let mut shape: Option<BankShape> = None;
        let (mut chunks, mut summaries) = (Vec::new(), Vec::new());
        for piece in 0..reader.pieces().len() {
            let entries = reader.owned_entries(piece, track_id, owner)?;
            if entries.is_empty() && shape.is_some() {
                continue;
            }
            let here = match bank_in(reader, piece, track_id, owner)? {
                Some(bank) => bank.map_err(|error| LevelsTrackError::Bank { piece, error })?,
                None if entries.is_empty() => continue,
                None => {
                    let error = BankError::Track;
                    return Err(LevelsTrackError::Bank { piece, error });
                }
            };
            if shape.as_ref().is_some_and(|s| *s != here) {
                return Err(LevelsTrackError::OtherBank { piece });
            }
            shape = Some(here);
            for entry in entries {
                let part = LevelsPart { piece, entry };
                match entry.kind {
                    BlockKind::Levels => chunks.push(part),
                    BlockKind::Summary if entry.tree == Tree::Levels.to_u8() => {
                        summaries.push(part);
                    }
                    _ => {}
                }
            }
        }
        // stable: chunks of one start keep the file's order
        chunks.sort_by_key(|p| p.entry.first_tick);
        Ok(Self {
            reader,
            shape: Arc::new(shape.ok_or(LevelsTrackError::Bank {
                piece: 0,
                error: BankError::Track,
            })?),
            chunks,
            summaries,
        })
    }

    /// The bank's signals.
    pub fn shape(&self) -> &Arc<BankShape> {
        &self.shape
    }

    /// The track's chunks by time.
    pub fn chunks(&self) -> &[LevelsPart] {
        &self.chunks
    }

    /// The track's summary blocks, piece by piece in file order. The entry's level and ticks say what one covers.
    pub fn summaries(&self) -> &[LevelsPart] {
        &self.summaries
    }

    /// The tick everything before is known at; None for a track without a chunk.
    pub fn known_to(&self) -> Option<i64> {
        self.chunks.iter().map(|p| p.entry.latest_end).max()
    }

    /// The number of the chunk that holds tick `at`: the last one that starts by then.
    pub fn chunk_at(&self, at: i64) -> Option<usize> {
        self.chunks
            .partition_point(|p| p.entry.first_tick <= at)
            .checked_sub(1)
    }

    /// The ticks chunk `i` speaks for: from its start to its end, or to the next one's start where that is earlier.
    fn span(&self, i: usize) -> Option<Range<i64>> {
        let e = &self.chunks.get(i)?.entry;
        let next = i.checked_add(1).and_then(|n| self.chunks.get(n));
        let end = next.map_or(e.latest_end, |n| n.entry.first_tick.min(e.latest_end));
        Some(e.first_tick..end)
    }

    /// Read chunk `i` into `buf`, whole or, where its payload is damaged, with what is left ([LevelsChunk::lost]).
    pub fn read<'b, 's>(
        &'s self,
        i: usize,
        buf: &'b mut Vec<u8>,
    ) -> Result<LevelsChunk<'b, 's>, LevelsTrackError<S::Error>> {
        let part = self.chunks.get(i).ok_or(LevelsTrackError::NoPart(i))?;
        let offset = self.reader.read_bytes(part.piece, &part.entry, buf)?;
        let refused = |error| LevelsTrackError::Read(ReadError::Block { offset, error });
        let chunk = Block::salvage(buf)
            .map_err(refused)?
            .chunk()
            .ok_or(refused(BlockError::NotChunk))?;
        if !part.entry.names_chunk(&chunk.head()) {
            let bad = crate::index::IndexError::BadEntries;
            return Err(LevelsTrackError::Read(ReadError::Index(bad)));
        }
        LevelsChunk::read(chunk, &self.shape)
            .map_err(|error| LevelsTrackError::Chunk { offset, error })
    }

    /// Read summary `i` of [Self::summaries].
    pub fn read_summary(
        &self,
        i: usize,
        buf: &mut Vec<u8>,
    ) -> Result<LevelsSummary, LevelsTrackError<S::Error>> {
        let part = self.summaries.get(i).ok_or(LevelsTrackError::NoPart(i))?;
        let offset = self.reader.read_bytes(part.piece, &part.entry, buf)?;
        Block::read(buf)
            .map_err(|error| LevelsTrackError::Read(ReadError::Block { offset, error }))?;
        LevelsSummary::read(buf, &self.shape)
            .map_err(|error| LevelsTrackError::Summary { offset, error })
    }

    /// The summaries still open at the end of piece `piece`, for a writer that goes on with it
    /// ([LevelsWriter::go_on]), and those a crash kept from being written.
    ///
    /// It reads the newest summaries of each level and the chunks after them. A block that doesn't read is left out:
    /// the changes in it are then in no summary, as its chunk or summary is lost.
    pub fn open_summaries(
        &self,
        piece: usize,
    ) -> Result<(LevelsSummaries, Vec<LevelsSummary>), LevelsTrackError<S::Error>> {
        let mut open = LevelsSummaries::default();
        let mut due = Vec::new();
        let mut buf = Vec::new();
        let mut from = i64::MIN;
        for level in (0..=super::SUMMARY_LEVEL_MAX).rev() {
            let mut to = from;
            for (i, p) in self.summaries.iter().enumerate() {
                let e = &p.entry;
                if p.piece != piece || e.level != level || e.first_tick < from {
                    continue;
                }
                to = to.max(e.latest_end);
                // one of the highest level is in no block above it
                if level < super::SUMMARY_LEVEL_MAX
                    && let Some(s) = left_out(self.read_summary(i, &mut buf))?
                {
                    due.extend(open.add_summary(s));
                }
            }
            from = to;
        }
        for (i, p) in self.chunks.iter().enumerate() {
            if p.piece == piece
                && p.entry.first_tick >= from
                && let Some(c) = left_out(self.read(i, &mut buf))?
            {
                due.extend(open.add(&c.head(), c.directory()));
            }
        }
        Ok((open, due))
    }

    /// Read the level of signal `signal` at tick `at`, after every change up to and at it, into `out`.
    pub fn level_at(
        &self,
        signal: u32,
        at: i64,
        out: &mut LevelBuf,
    ) -> Result<LevelAt, LevelsTrackError<S::Error>> {
        let Some(i) = self.chunk_at(at) else {
            return Ok(LevelAt::Before);
        };
        let end = self.span(i).map_or(at, |s| s.end);
        if at >= end {
            return Ok(if i.checked_add(1) == Some(self.chunks.len()) {
                LevelAt::NotYet
            } else {
                LevelAt::Gap {
                    from: end,
                    cause: GapCause::NOT_KNOWN,
                }
            });
        }
        self.level_in(i, signal, UpTo::After(at), out)
    }

    /// The level of signal `signal` in chunk `i`.
    ///
    /// Where the chunk's frame is damaged, the chunk before says how this one starts, if it is whole and ends where
    /// this one starts; else the signal is not known up to its first change.
    fn level_in(
        &self,
        i: usize,
        signal: u32,
        up_to: UpTo,
        out: &mut LevelBuf,
    ) -> Result<LevelAt, LevelsTrackError<S::Error>> {
        let (mut buf, mut stretch) = (Vec::new(), StretchBuf::default());
        let start = self.chunks.get(i).map_or(i64::MIN, |p| p.entry.first_tick);
        let Some(chunk) = left_out(self.read(i, &mut buf))? else {
            return Ok(lost(start));
        };
        let found = chunk.level_at(signal, up_to, &mut stretch, out);
        if let Some(found) = found.map_err(|error| self.chunk_error(i, error))? {
            return Ok(found);
        }
        let Some(before) = i.checked_sub(1).filter(|b| self.ends_at(*b, start)) else {
            return Ok(lost(start));
        };
        let Some(chunk) = left_out(self.read(before, &mut buf))?.filter(LevelsChunk::is_whole)
        else {
            return Ok(lost(start));
        };
        let found = chunk.level_at(signal, UpTo::After(start), &mut stretch, out);
        let found = found.map_err(|error| self.chunk_error(before, error))?;
        Ok(match found {
            Some(LevelAt::Level { .. }) => LevelAt::Level { since: None },
            Some(other) => other,
            None => lost(start),
        })
    }

    /// Whether chunk `i` ends at tick `at`.
    fn ends_at(&self, i: usize, at: i64) -> bool {
        self.chunks.get(i).is_some_and(|p| p.entry.latest_end == at)
    }

    fn chunk_error(&self, i: usize, error: LevelsReadError) -> LevelsTrackError<S::Error> {
        let offset = self.chunks.get(i).map_or(0, |p| p.entry.offset);
        LevelsTrackError::Chunk { offset, error }
    }

    /// Hand each damaged part of the track's chunks to `take`, in the order of time, until that breaks.
    ///
    /// It names what a read only shows as not known, and a damaged frame also where the chunk before makes up for it.
    /// A stretch that signals share is named for each of them.
    pub fn damage(
        &self,
        mut take: impl FnMut(LevelsDamage) -> ControlFlow<()>,
    ) -> Result<(), LevelsTrackError<S::Error>> {
        let (mut buf, mut stretch) = (Vec::new(), StretchBuf::default());
        for (chunk, part) in self.chunks.iter().enumerate() {
            let mut say = |what| {
                take(LevelsDamage {
                    chunk,
                    piece: part.piece,
                    offset: part.entry.offset,
                    what,
                })
            };
            let Some(c) = left_out(self.read(chunk, &mut buf))? else {
                if say(LevelsLost::Chunk).is_break() {
                    return Ok(());
                }
                continue;
            };
            if c.frame_lost() && say(LevelsLost::Frame).is_break() {
                return Ok(());
            }
            for e in c.directory().entries().iter().filter(|e| !e.is_gap()) {
                let what = LevelsLost::Stretch {
                    signal: e.signal,
                    first: e.first,
                    last: e.last,
                    changes: e.changes,
                };
                if c.changes(e, &mut stretch).is_err() && say(what).is_break() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Hand each thing signal `signal` does in `ticks` to `take`, in the order of time, until that breaks.
    ///
    /// First comes its level before the changes at the first tick, or a gap; then every change in `ticks`, as columns,
    /// a stretch at a time. So reads of adjoining ranges give each change once. A stretch or a chunk that doesn't
    /// read is a gap of cause [GapCause::LOST].
    pub fn steps(
        &self,
        signal: u32,
        ticks: Range<i64>,
        mut take: impl FnMut(LevelsStep<'_>) -> ControlFlow<()>,
    ) -> Result<(), LevelsTrackError<S::Error>> {
        let (mut buf, mut stretch) = (Vec::new(), StretchBuf::default());
        let mut first = self.chunk_at(ticks.start).unwrap_or(0);
        // a chunk that ends at the first tick may hold changes there: it was full before the tick was over
        while let Some(before) = first.checked_sub(1)
            && self.span(before).is_some_and(|s| s.end >= ticks.start)
        {
            first = before;
        }
        let mut now = Known {
            signal,
            level: None,
            cause: GapCause::NOT_KNOWN,
            whole_to: None,
        };
        let mut at = ticks.start;
        for i in first..self.chunks.len() {
            let Some(span) = self.span(i).filter(|s| s.start < ticks.end) else {
                break;
            };
            // between two chunks, or before the first
            if at < span.start
                && now
                    .gap(at..span.start, GapCause::NOT_KNOWN, &mut take)
                    .is_break()
            {
                return Ok(());
            }
            at = at.max(span.start);
            let part = at..span.end.min(ticks.end);
            // changes at the end count, but where the next chunk starts before it and speaks from there on
            let whole = self
                .chunks
                .get(i)
                .is_some_and(|p| p.entry.latest_end == span.end);
            let to = span.end.saturating_add(i64::from(whole)).min(ticks.end);
            let chunk = left_out(self.read(i, &mut buf))?;
            let flow = match &chunk {
                None => now.gap(part.clone(), GapCause::LOST, &mut take),
                Some(chunk) => {
                    let start = if i == first {
                        let mut level = LevelBuf::default();
                        Start::Read(
                            self.level_in(i, signal, UpTo::Before(at), &mut level)?,
                            level,
                        )
                    } else {
                        Start::Joined
                    };
                    now.chunk(chunk, start, part.clone(), to, &mut stretch, &mut take)
                }
            };
            if flow.is_break() {
                return Ok(());
            }
            let whole = chunk.as_ref().is_some_and(LevelsChunk::is_whole);
            now.whole_to = self
                .chunks
                .get(i)
                .filter(|_| whole)
                .map(|p| p.entry.latest_end);
            at = part.end;
        }
        Ok(())
    }
}

/// How far a level is read: the changes before a tick, or those at it too.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UpTo {
    Before(i64),
    After(i64),
}

impl UpTo {
    /// Whether a change at tick `t` counts.
    pub(super) fn takes(self, t: i64) -> bool {
        match self {
            Self::Before(at) => t < at,
            Self::After(at) => t <= at,
        }
    }
}

/// What a read knows of its signal where it enters a chunk.
enum Start {
    /// The read starts in this chunk, with this level.
    Read(LevelAt, LevelBuf),
    /// The read comes from the chunk before.
    Joined,
}

/// What a read of one signal has said so far.
struct Known {
    signal: u32,
    /// The level in force; None where it isn't known
    level: Option<LevelBuf>,
    cause: GapCause,
    /// Where the chunk before ends; None where that isn't whole
    whole_to: Option<i64>,
}

impl Known {
    fn gap(
        &mut self,
        ticks: Range<i64>,
        cause: GapCause,
        take: &mut impl FnMut(LevelsStep<'_>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        self.level = None;
        self.cause = cause;
        take(LevelsStep::Gap {
            from: ticks.start,
            to: ticks.end,
            cause,
        })
    }

    /// Say the level at the start of `ticks` where it isn't the one said before.
    fn enter(
        &mut self,
        chunk: &LevelsChunk<'_, '_>,
        start: Start,
        ticks: &Range<i64>,
        take: &mut impl FnMut(LevelsStep<'_>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let level = match start {
            Start::Read(LevelAt::Level { .. }, level) => Some(level),
            Start::Read(LevelAt::Gap { cause, .. }, _) => {
                self.cause = cause;
                None
            }
            Start::Read(..) => None,
            // the chunk before said it
            Start::Joined if chunk.frame_lost() => {
                let level = self.level.take();
                if self.whole_to == Some(chunk.head().first_tick) {
                    // the same as said before: nothing to say, and a gap goes on
                    self.level = level;
                    return ControlFlow::Continue(());
                }
                self.cause = GapCause::LOST;
                None
            }
            Start::Joined => {
                let mut level = LevelBuf::default();
                let known = chunk.level_at_start(self.signal, &mut level);
                if known && self.level.as_ref() == Some(&level) {
                    return ControlFlow::Continue(());
                }
                if !known && self.level.is_some() {
                    self.cause = GapCause::NOT_KNOWN;
                }
                known.then_some(level)
            }
        };
        let Some(level) = level else {
            return self.gap(ticks.clone(), self.cause, take);
        };
        let level = self.level.insert(level);
        take(LevelsStep::Level {
            at: ticks.start,
            level: level.planes(),
        })
    }

    /// The part `ticks` of one chunk, with its changes before `to`.
    fn chunk(
        &mut self,
        chunk: &LevelsChunk<'_, '_>,
        start: Start,
        ticks: Range<i64>,
        to: i64,
        stretch: &mut StretchBuf,
        take: &mut impl FnMut(LevelsStep<'_>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        self.enter(chunk, start, &ticks, take)?;
        let words = chunk.width(self.signal).map_or(1, |w| w.words());
        for e in chunk.directory().of_signal(self.signal) {
            if e.first >= to {
                break;
            }
            if e.is_gap() || chunk.changes(e, stretch).is_err() {
                // one that starts before the read is in the level at its start
                if e.first >= ticks.start {
                    let cause = if e.is_gap() { e.cause } else { GapCause::LOST };
                    self.gap(e.first..ticks.end, cause, take)?;
                }
                continue;
            }
            let from = stretch.ticks().partition_point(|t| *t < ticks.start);
            let past = stretch.ticks().partition_point(|t| *t < to);
            let n = past.saturating_sub(from);
            let (Some(at), Some(levels), Some(last)) = (
                stretch.ticks().get(from..past).filter(|t| !t.is_empty()),
                stretch.levels().part(from, n, words),
                past.checked_sub(1)
                    .and_then(|k| stretch.levels().part(k, 1, words)),
            ) else {
                continue;
            };
            self.level.get_or_insert_default().set(last, words);
            take(LevelsStep::Changes { ticks: at, levels })?;
        }
        ControlFlow::Continue(())
    }
}

fn lost(from: i64) -> LevelAt {
    LevelAt::Gap {
        from,
        cause: GapCause::LOST,
    }
}

/// `r`, None where the block read is damaged; a failing source stays an error.
fn left_out<T, E>(r: Result<T, LevelsTrackError<E>>) -> Result<Option<T>, LevelsTrackError<E>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(
            LevelsTrackError::Read(ReadError::Block { .. })
            | LevelsTrackError::Chunk { .. }
            | LevelsTrackError::Summary { .. },
        ) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The bank piece `piece` defines for the track; None where no definition of it is found there.
fn bank_in<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    track_id: TrackId,
    owner: OwnerId,
) -> Result<Option<Result<BankShape, BankError>>, LevelsTrackError<S::Error>> {
    let info = reader.pieces().get(piece);
    let end = info.map_or(0, |p| p.end.saturating_sub(p.start));
    let defs = reader.definitions_of(piece, end, |s| matches!(s, Slot::Track { .. }))?;
    for state in defs.items.values() {
        let Ok(Describe::Track(t)) = Describe::from_ww_bytes(&state.item) else {
            continue;
        };
        // a definition of the piece's owner names none
        let ours = t.owner == [0; 32] || OwnerId(t.owner) == owner || owner == OwnerId::NONE;
        if t.id() == track_id
            && ours
            && let Some(bank) = t.levels()
        {
            return Ok(Some(BankShape::of(bank)));
        }
    }
    Ok(None)
}
