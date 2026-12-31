//! Reading a levels chunk: its frame and directory at once, a stretch when it is asked for.

use super::directory::GapCause;
use super::directory::Totals;
use super::frame::LevelBuf;
use super::stretch::{Stretch, StretchError};
use super::{BankShape, Directory, DirectoryError, Frame, FrameError, StretchBuf, StretchEntry};
use super::{LEVELS_CHANGES_MAX, LevelAt, SignalWidth, UpTo};
use crate::chunk::u32_len;
use crate::{BlockKind, BoundError, Chunk, ChunkHead, Codec, ColumnKind, FromFile};

/// Why a levels chunk, or one of its stretches, can't be read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LevelsReadError {
    /// The chunk is of another kind.
    Kind(BlockKind),
    /// More changes than [LEVELS_CHANGES_MAX].
    Changes(BoundError),
    /// The chunk hasn't this column where a levels chunk has it.
    Column(ColumnKind),
    /// The column, or the stretch asked for, lies in a segment that doesn't match its CRC.
    Damaged(ColumnKind),
    /// The frame doesn't read.
    Frame(FrameError),
    /// The directory doesn't read.
    Directory(DirectoryError),
    /// The stretches are in a codec this reader doesn't know.
    Codec(Codec),
    /// The stretch doesn't read.
    Stretch(StretchError),
    /// The stretch is a gap, or of another chunk.
    NoStretch,
}

impl core::fmt::Display for LevelsReadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Kind(k) => write!(f, "a chunk of kind {}, not a levels chunk", k.to_u8()),
            Self::Changes(e) => write!(f, "changes: {e}"),
            Self::Column(k) => write!(f, "no {} column where one is due", k.named()),
            Self::Damaged(k) => write!(f, "the {} column is damaged here", k.named()),
            Self::Frame(e) => write!(f, "level frame: {e}"),
            Self::Directory(e) => write!(f, "level directory: {e}"),
            Self::Codec(c) => write!(f, "level stretches in unknown codec {}", c.0),
            Self::Stretch(e) => write!(f, "level stretch: {e}"),
            Self::NoStretch => write!(f, "not a stretch of changes of this chunk"),
        }
    }
}

impl core::error::Error for LevelsReadError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Changes(e) => Some(e),
            Self::Frame(e) => Some(e),
            Self::Directory(e) => Some(e),
            Self::Stretch(e) => Some(e),
            _ => None,
        }
    }
}

/// A levels chunk whose frame and directory are read.
#[derive(Clone, Debug)]
pub struct LevelsChunk<'b, 's> {
    chunk: Chunk<'b>,
    shape: &'s BankShape,
    frame: Frame,
    frame_lost: bool,
    directory: Directory,
}

impl<'b, 's> LevelsChunk<'b, 's> {
    /// Read the frame and the directory of `chunk`, a chunk of a bank of `shape`, whole or salvaged. The stretches
    /// are neither read nor checked.
    pub fn read(chunk: Chunk<'b>, shape: &'s BankShape) -> Result<Self, LevelsReadError> {
        let head = chunk.head();
        if head.kind != BlockKind::Levels {
            return Err(LevelsReadError::Kind(head.kind));
        }
        let changes = FromFile::new(head.count)
            .bounded(LEVELS_CHANGES_MAX)
            .map_err(LevelsReadError::Changes)?;
        let column = |i: usize, kind| {
            chunk
                .column(i)
                .filter(|c| c.kind == kind)
                .ok_or(LevelsReadError::Column(kind))
        };
        let good = |i: usize, kind| {
            let c = column(i, kind)?;
            if chunk.column_damaged(&c) {
                return Err(LevelsReadError::Damaged(kind));
            }
            Ok(c)
        };
        let frame = column(0, ColumnKind::LEVEL_FRAME)?;
        let directory = good(1, ColumnKind::LEVEL_DIRECTORY)?;
        let stretches = column(2, ColumnKind::LEVEL_STRETCHES)?;
        if stretches.codec != Codec::LEVEL_STRETCHES {
            return Err(LevelsReadError::Codec(stretches.codec));
        }
        let totals = Totals {
            start: head.first_tick,
            last: head.last_tick,
            end: head.latest_end,
            changes,
            bytes: stretches.bytes.len(),
        };
        let directory = Directory::read(directory.codec, directory.bytes, shape, totals)
            .map_err(LevelsReadError::Directory)?;
        let frame_lost = chunk.column_damaged(&frame);
        let frame = if frame_lost {
            Frame::unknown(shape)
        } else {
            Frame::read(frame.codec, frame.bytes, shape).map_err(LevelsReadError::Frame)?
        };
        Ok(Self {
            chunk,
            shape,
            frame,
            frame_lost,
            directory,
        })
    }

    /// The chunk's head: its start, last change and end are the ticks `first_tick`, `last_tick` and `latest_end`.
    pub fn head(&self) -> ChunkHead {
        self.chunk.head()
    }

    /// What each signal is at the chunk's start, before its changes: none known where [Self::frame_lost] says so.
    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    /// Whether the frame lies in a damaged segment.
    ///
    /// Each signal is then not known from the chunk's start to its first change here, unless the chunk before is whole
    /// and ends where this one starts: its last levels are what this frame said.
    pub fn frame_lost(&self) -> bool {
        self.frame_lost
    }

    /// Whether no byte of the frame or a stretch lies in a damaged segment.
    pub fn is_whole(&self) -> bool {
        !self.frame_lost && self.lost().next().is_none()
    }

    /// The stretches whose bytes lie in a damaged segment, of every signal that names them.
    pub fn lost(&self) -> impl Iterator<Item = &StretchEntry> {
        self.directory
            .entries()
            .iter()
            .filter(|e| !e.is_gap() && self.is_lost(e))
    }

    /// Whether a byte of the stretch lies in a damaged segment.
    fn is_lost(&self, entry: &StretchEntry) -> bool {
        self.chunk.column(2).is_none_or(|c| {
            let range = entry.range();
            self.chunk.range_damaged(
                c.offset.saturating_add(range.start)..c.offset.saturating_add(range.end),
            )
        })
    }

    /// The stretches.
    pub fn directory(&self) -> &Directory {
        &self.directory
    }

    /// Read the level of signal `signal` at the chunk's start into `out`; false where it isn't known.
    pub fn level_at_start(&self, signal: u32, out: &mut LevelBuf) -> bool {
        self.frame.level(self.shape, signal, out)
    }

    /// The level of signal `signal` after the changes `up_to` names, into `out`.
    ///
    /// None where only the chunk's frame says it and that is lost ([Self::frame_lost]). A tick past the chunk's end
    /// gives the level at the end.
    pub fn level_at(
        &self,
        signal: u32,
        up_to: UpTo,
        stretch: &mut StretchBuf,
        out: &mut LevelBuf,
    ) -> Result<Option<LevelAt>, LevelsReadError> {
        let width = self.width(signal).ok_or(LevelsReadError::NoStretch)?;
        let entries = self.directory.of_signal(signal);
        let Some(e) = entries.iter().rfind(|e| up_to.takes(e.first)) else {
            let from = self.head().first_tick;
            return Ok(if self.frame_lost {
                None
            } else if self.level_at_start(signal, out) {
                Some(LevelAt::Level { since: None })
            } else {
                Some(LevelAt::Gap {
                    from,
                    cause: GapCause::NOT_KNOWN,
                })
            });
        };
        let gap = |cause| {
            Ok(Some(LevelAt::Gap {
                from: e.first,
                cause,
            }))
        };
        if e.is_gap() {
            return gap(e.cause);
        }
        if self.changes(e, stretch).is_err() {
            return gap(GapCause::LOST);
        }
        let last = stretch.ticks().partition_point(|t| up_to.takes(*t));
        let words = width.words();
        let last = last.checked_sub(1);
        let level = last.and_then(|k| {
            let since = stretch.ticks().get(k).copied();
            Some((since, stretch.levels().part(k, 1, words)?))
        });
        // the stretch's first change counts, so there is one
        let (since, level) = level.ok_or(LevelsReadError::NoStretch)?;
        out.set(level, words);
        Ok(Some(LevelAt::Level { since }))
    }

    /// Unpack the changes of `entry`, a stretch of this chunk's directory, into `out`.
    ///
    /// [LevelsReadError::Damaged] where a byte of it lies in a damaged segment: its signal isn't known from its first
    /// change to the first change of the signal's next stretch.
    pub fn changes(
        &self,
        entry: &StretchEntry,
        out: &mut StretchBuf,
    ) -> Result<(), LevelsReadError> {
        out.clear();
        let signal = self
            .shape
            .signal(entry.signal)
            .filter(|_| !entry.is_gap())
            .ok_or(LevelsReadError::NoStretch)?;
        let column = self
            .chunk
            .column(2)
            .ok_or(LevelsReadError::Column(ColumnKind::LEVEL_STRETCHES))?;
        let bytes = column
            .bytes
            .get(entry.range())
            .ok_or(LevelsReadError::NoStretch)?;
        if self.is_lost(entry) {
            return Err(LevelsReadError::Damaged(ColumnKind::LEVEL_STRETCHES));
        }
        let stretch = Stretch {
            width: signal.width,
            changes: u32_len(entry.changes),
            first: entry.first,
            last: entry.last,
            seen: entry.seen,
        };
        out.read(&stretch, bytes).map_err(LevelsReadError::Stretch)
    }

    /// The width of signal `signal`; None past the bank's last.
    pub fn width(&self, signal: u32) -> Option<SignalWidth> {
        self.shape.signal(signal).map(|s| s.width)
    }
}
