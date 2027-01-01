//! Following a chain while another process writes it: [ChainFollower] hands out each block once it checks, piece after
//! piece.
//!
//! A follower reads the piece being written by its valid prefix ([FileBlocks]) and remembers where that prefix ends
//! ([WalkPoint]). When the file grows it reads on from there; what it read past the point and didn't hand out (a block
//! the writer is still writing, or a torn end a crash left) is read again. A writer that resumes after a crash cuts
//! back that torn end, and the blocks that wait for one after them: puts that belong with the next block, and a piece's
//! end before its tail. The follower holds such blocks back until the block they wait for checks, then hands them out
//! with it. So it never hands out a block that doesn't check, and never one that a resume took back, and a group of
//! puts ([TapeWriter::put_group](ww_tape::TapeWriter::put_group)) or a unit of chunks reaches its reader whole. Of a
//! held block it keeps only the place, at most [RUN_BLOCKS_MAX] of them, and reads its bytes again, through the file it
//! has open, as it hands it out; it takes the definitions a block carries as it hands the block out. A group of puts
//! with a block that doesn't read it hands out none of, as a scan drops it ([FLAG_GROUP]).
//!
//! At the tail of a piece whose close names a next piece, and once every block up to it is handed out, the follower
//! moves to the next piece's file ([crate::piece_name]); in a chain of one file ([PieceTapes::One]) the next piece
//! follows in the same file. A piece closed and written on again ([append](ww_tape::piece)) reads on after its tail. A
//! next piece removed before the follower reached it (the oldest trimmed,
//! [PieceChain::remove](ww_tape::PieceChain::remove)) is passed over: the walk goes on at the first piece file there.
//! One removed while the follower is in it, whose bytes are gone, is told first ([FollowError::Removed]). It holds the
//! definitions the blocks carry ([ChainFollower::definitions]), so a reader decodes what it hands out
//! ([TrackFollower]).
//!
//! It wakes on inotify where there is one (Linux), else it looks again every [FollowOptions::poll]; the poll also
//! bounds a wait under inotify, for file systems that don't report changes. A task waits as a thread does, in
//! [ChainFollower::wait_next_async] and [TrackFollower::wait_next_async]: a thread of the follower's own does the
//! waiting and wakes it, so they need no async runtime. A thread that must not hold the follower while it waits (one
//! that shares it behind a lock) waits on a watch of its own ([ChainFollower::wake]), then reads with
//! [ChainFollower::try_next].
//!
//! Several chains, one per process, merge by time in a [TimeMerge].
//!
//! A follower reads the files of this machine ([LocalChain]) unless it is given others ([ChainFollower::over] a
//! [ChainFiles]). Such files may be replaced while they are followed, for one by a home that lists a resumed piece as
//! new bytes. The follower opens the piece again and goes on in the new file when three blocks lie there as it read them:
//! the last one, one of the newest of data and the piece's head. A seal writes the head again, and with it the blocks that
//! hold hashes: then those need the same number and session, and the block of data still proves the recording. Else what
//! the follower handed out is of no use there, and it says so ([FollowError::Replaced]). A file of this machine that
//! another is renamed over stays open, and the follower reads on in it: it doesn't look at the path again, so an
//! application that expects such a rename compares the path's file itself.
//!
//! # Errors
//!
//! No block is passed over in silence, and a caller that goes on after an error gets every block once and in order:
//!
//! - a read that failed ([FollowError::Io]) is made again by the next call, whatever its kind;
//! - an error about one block ([FollowError::Definitions], [FollowError::Track]) is told once, and the next call goes
//!   on;
//! - so is a piece removed under the follower ([FollowError::Removed]), which goes on at the first piece there;
//! - an error that ends the chain ([FollowError::RunTooLong], [FollowError::Replaced]) comes after the blocks before it
//!   and is told once. Each later call gives None, at once from a wait too, and [ChainFollower::ended] says why.

mod files;
mod merge;
mod track;
mod wake;

use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::ops::{ControlFlow, Range};
use std::path::Path;
use std::time::{Duration, Instant};

use ww_tape::group_marks::{Link, Marks, link};
use ww_tape::index::{IndexBlock, IndexEntry, IndexKind};
use ww_tape::piece::{PieceHeadBlock, Tail, TrackHash, UnitHash, payload_hash};
use ww_tape::{
    BlockBuf, BlockKind, ByteSource, Cut, Definitions, DescribeError, FLAG_GROUP, FLAG_GROUP_START,
    FLAG_PAYLOAD_UNCHECKED, FLAG_WITH_NEXT, FileBlocks, FileError, HEADER_LEN, Integrity,
    MAX_BLOCK_LEN, Medium, OwnerId, PieceTapes, RUN_BLOCKS_MAX, ReadError, RecordTrack, SessionTag,
    TAIL_LEN, TapeReader, WalkPoint, block_len,
};
use ww_tape_codecs::crc32c::Crc32c;

pub use files::{ChainFiles, ChainWake, FollowedFile, LocalChain, TaskWake};
pub use merge::{Merged, TimeMerge};
pub use track::{LevelsBlock, SeriesSamples, TrackError, TrackFollower, TrackItem, TrackItems};

pub use wake::FollowWake;

use files::ReadFrom;
use wake::Wake;

/// Default of [FollowOptions::poll].
pub const POLL_DEFAULT: Duration = Duration::from_millis(100);

/// Most blocks read for one of data ([last_at]): blocks of definitions are passed over.
const KEPT_LOOK_MAX: usize = 16;

/// Bytes of blocks a look reads ahead, give or take a block: the next look reads on. A whole piece in memory would cost
/// more, in pages asked of the system, than reading it.
const QUEUE_BYTES_MAX: usize = 1 << 20;

/// Where a [ChainFollower] starts.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum FollowStart {
    /// At the first block of the oldest piece there.
    #[default]
    First,
    /// At the first block of the newest piece there.
    Newest,
    /// After the blocks there now: only blocks written later are handed out. The definitions of the newest piece
    /// are held from the start.
    End,
}

/// Where a [ChainFollower] starts after a checkpoint or close a reader found, holding the definitions in force there.
///
/// Right after a piece's newest checkpoint ([PieceInfo::after_checkpoint](ww_tape::PieceInfo::after_checkpoint)), or
/// after its close ([TapeReader::after_close]).
///
/// A reader that read the piece's index already hands its follower what lies before the checkpoint itself; the
/// follower reads only the blocks after it: the end of a long piece costs what its last stretch costs.
///
/// It knows the last block before its place and the piece's head by their numbers, sessions and CRCs, and one of the
/// newest blocks of data by the hash its index entry holds, or by its CRC where that has none. A follower checks that the file it opens holds them, sealed since or not; its first call says
/// [FollowError::Replaced] where it doesn't, as when another file took the path since the reader opened it. Making one
/// costs the same however long the piece is: of its index it takes the definitions and the end of one list
/// ([TapeReader::last_data_entries]).
#[derive(Clone, Debug)]
pub struct FollowFrom {
    piece: u64,
    point: WalkPoint,
    /// What lies before the point
    last: Last,
    defs: Definitions,
    owner: Option<OwnerId>,
    /// The point is right after a close that names no next piece
    closed: bool,
}

/// The definitions in force at byte `offset` of piece `i` of `reader` (`u64::MAX`: at its end), held; None when a
/// block of them doesn't read, or the index doesn't cover all before `offset`.
fn held<S: ByteSource>(
    reader: &TapeReader<S>,
    i: usize,
    offset: u64,
) -> Result<Option<Definitions>, ReadError<S::Error>> {
    let at = reader.definitions_at(i, offset)?;
    if !at.lost.is_empty() || !at.uncovered.is_empty() || at.spent {
        return Ok(None);
    }
    let mut defs = Definitions::new();
    if defs
        .take_items(at.items.values().map(|s| s.item.as_slice()))
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(defs))
}

/// What lies before the point right after the checkpoint or tail that takes the bytes `at` of `reader`, in its piece
/// `i`; None where that doesn't read.
fn last_at<S: ByteSource>(
    reader: &TapeReader<S>,
    i: usize,
    at: &Range<u64>,
) -> Result<Option<Last>, ReadError<S::Error>> {
    let Some(block) = read_block(reader, at)? else {
        return Ok(None);
    };
    let Some(info) = reader.pieces().get(i) else {
        return Ok(None);
    };
    let head = head_at(reader, info.start)?;
    let mut entries = reader.last_data_entries(i, KEPT_LOOK_MAX)?;
    entries.retain(|e| info.start.saturating_add(e.offset) < at.start);
    // an entry with its chunk's hash says what the chunk is: nothing more is read
    let listed = entries.iter().find(|e| !e.unit.is_none());
    let mut kept = listed.map(|e| Data {
        offset: info.start.saturating_add(e.offset),
        len: usize::try_from(e.len).unwrap_or(usize::MAX),
        known: Known::Unit(e.unit),
        is_named: names(&block, e),
    });
    for e in &entries {
        if kept.is_some() {
            break;
        }
        let start = info.start.saturating_add(e.offset);
        let end = start.saturating_add(u64::from(e.len));
        let read = read_block(reader, &(start..end))?;
        kept = read.as_ref().and_then(|b| Data::of(start, b));
    }
    Ok(Some(Last {
        block: Held::of(at.start, &block),
        head,
        kept,
    }))
}

/// Whether the checkpoint or tail `last` holds the hash of the chunk of `e`, or one made of it: the same `last` then
/// ends the same data.
fn names(last: &BlockBuf, e: &IndexEntry) -> bool {
    let b = last.block();
    match IndexBlock::read(&b) {
        Ok(ix) => ix
            .entries()
            .any(|x| (x.offset, x.unit) == (e.offset, e.unit)),
        // a tail holds the hash of all the piece's content
        Err(_) => b.kind == BlockKind::Tail,
    }
}

/// The piece head at `start` of `reader`, its length from its header; None where none reads there.
fn head_at<S: ByteSource>(
    reader: &TapeReader<S>,
    start: u64,
) -> Result<Option<Held>, ReadError<S::Error>> {
    let size = reader.source().size().map_err(ReadError::Source)?;
    let left = size.saturating_sub(start);
    if left < wide(HEADER_LEN) {
        return Ok(None);
    }
    let mut header = [0u8; HEADER_LEN];
    reader
        .source()
        .read_at(start, &mut header)
        .map_err(ReadError::Source)?;
    let len = block_len(&header).ok().filter(|n| *n <= MAX_BLOCK_LEN);
    let Some(len) = len.map(wide).filter(|n| *n <= left) else {
        return Ok(None);
    };
    let head = block_at(reader, &(start..start.saturating_add(len)))?;
    Ok(head.filter(|b| b.kind == BlockKind::PieceHead))
}

/// The block that takes the bytes `at` of `reader`, as a follower knows it again; None where no block reads there.
fn block_at<S: ByteSource>(
    reader: &TapeReader<S>,
    at: &Range<u64>,
) -> Result<Option<Held>, ReadError<S::Error>> {
    let block = read_block(reader, at)?;
    Ok(block.map(|b| Held::of(at.start, &b)))
}

/// The block that takes the bytes `at` of `reader`; None where no block reads there.
fn read_block<S: ByteSource>(
    reader: &TapeReader<S>,
    at: &Range<u64>,
) -> Result<Option<BlockBuf>, ReadError<S::Error>> {
    let len = at.end.checked_sub(at.start).map(usize::try_from);
    let Some(Ok(len)) = len else {
        return Ok(None);
    };
    let mut bytes = vec![0u8; len];
    reader
        .source()
        .read_at(at.start, &mut bytes)
        .map_err(ReadError::Source)?;
    Ok(BlockBuf::new(bytes).ok())
}

impl FollowFrom {
    /// Right after the newest checkpoint of piece `i` of `reader`, whose file is piece file `seq` (0 with
    /// [PieceTapes::One]). None when the piece wasn't found by a checkpoint, or the checkpoint or a block of the
    /// definitions in force there doesn't read: a follower then starts at the piece's first block.
    pub fn checkpoint<S: ByteSource>(
        reader: &TapeReader<S>,
        i: usize,
        seq: u64,
    ) -> Result<Option<Self>, ReadError<S::Error>> {
        let Some(info) = reader.pieces().get(i) else {
            return Ok(None);
        };
        let (Some(point), Some(checkpoint)) = (info.after_checkpoint(), info.newest_checkpoint())
        else {
            return Ok(None);
        };
        let Some(last) = last_at(reader, i, &checkpoint)? else {
            return Ok(None);
        };
        let Some(in_piece) = point.offset().checked_sub(info.start) else {
            return Ok(None);
        };
        let Some(defs) = held(reader, i, in_piece)? else {
            return Ok(None);
        };
        let owner = reader.head(i)?.head.as_ref().map(|(h, _)| h.ident.owner);
        Ok(Some(Self {
            piece: seq,
            point,
            last,
            defs,
            owner,
            closed: false,
        }))
    }

    /// Right after the close of piece `i` of `reader`, a chain in one file ([PieceTapes::One]): at the next piece's
    /// head, holding the definitions in force at the piece's end, as a follower from the first block holds them there.
    /// None when the piece wasn't found with its tail, or the tail or a block of those definitions doesn't read: a
    /// follower then starts at an older point. A piece just cut has no checkpoint yet: the close before it bounds the walk.
    pub fn after_close<S: ByteSource>(
        reader: &TapeReader<S>,
        i: usize,
    ) -> Result<Option<Self>, ReadError<S::Error>> {
        let Some(point) = reader.after_close(i)? else {
            return Ok(None);
        };
        let Some(info) = reader.pieces().get(i) else {
            return Ok(None);
        };
        let tail = point.offset().saturating_sub(wide(TAIL_LEN))..point.offset();
        let Some(last) = last_at(reader, i, &tail)? else {
            return Ok(None);
        };
        let Some(defs) = held(reader, i, u64::MAX)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            piece: 0,
            point,
            last,
            defs,
            owner: reader.head(i)?.head.as_ref().map(|(h, _)| h.ident.owner),
            closed: info.tail.as_ref().is_some_and(|t| t.next.is_none()),
        }))
    }

    /// Where in its file the follower starts: every block before it is the reader's.
    pub fn offset(&self) -> u64 {
        self.point.offset()
    }
}

/// Options of a [ChainFollower].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FollowOptions {
    pub start: FollowStart,
    /// How long a wait lasts at most before the follower looks again, also under inotify.
    pub poll: Duration,
    /// Whether the chain keeps each piece in a file of its own in a directory, or every piece in one file.
    pub tapes: PieceTapes,
}

impl Default for FollowOptions {
    fn default() -> Self {
        Self {
            start: FollowStart::First,
            poll: POLL_DEFAULT,
            tapes: PieceTapes::Each,
        }
    }
}

/// A block a [ChainFollower] handed out: it checks, and it lies in the valid prefix of its piece.
#[derive(Clone, Debug)]
pub struct Followed {
    /// The sequence number of its piece file (0 with [PieceTapes::One]: every piece is in one file).
    pub piece: u64,
    /// Where it starts in its file.
    pub offset: u64,
    pub block: BlockBuf,
}

/// Why a [ChainFollower] could not read on.
#[derive(Debug)]
#[non_exhaustive]
pub enum FollowError {
    /// Reading the chain's directory or a piece file failed; the next call tries again, and no block is lost.
    Io(std::io::Error),
    /// The definitions of a block handed out don't hold together with those before (a writer bug or damage): the
    /// block is handed out still, the definitions before it stay.
    Definitions { offset: u64, error: DescribeError },
    /// A chunk of the track a [TrackFollower] follows, at `offset`, didn't decode; the follower reads on after it.
    Track { offset: u64, error: TrackError },
    /// Piece `piece` was removed before the follower had read it to its end, and its bytes are gone: the blocks it held
    /// past the last one handed out are lost. The next call goes on at the first piece there.
    Removed { piece: u64 },
    /// The run of blocks belonging with a block after them ([FLAG_WITH_NEXT]) that starts at `offset` goes on past
    /// [RUN_BLOCKS_MAX] blocks, longer than any writer makes (damage): the chain ends before it
    /// ([ChainFollower::ended]).
    RunTooLong { offset: u64 },
    /// The file of piece `piece` was replaced or changed so that it no longer holds a block read before: the chain ends
    /// here ([ChainFollower::ended]). A new follower reads the new file from its start.
    Replaced { piece: u64 },
}

impl core::fmt::Display for FollowError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "reading the chain: {e}"),
            Self::Definitions { offset, .. } => {
                write!(
                    f,
                    "the definitions of the block at byte {offset} don't hold"
                )
            }
            Self::Track { offset, .. } => write!(f, "the chunk at byte {offset} doesn't decode"),
            Self::Removed { piece } => {
                write!(f, "piece {piece} was removed before it was read to its end")
            }
            Self::RunTooLong { offset } => write!(
                f,
                "the run of blocks belonging with a block after them at byte {offset} is longer than {RUN_BLOCKS_MAX} blocks"
            ),
            Self::Replaced { piece } => {
                write!(
                    f,
                    "the file of piece {piece} no longer holds what was read of it"
                )
            }
        }
    }
}

impl core::error::Error for FollowError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Definitions { error, .. } => Some(error),
            Self::Track { error, .. } => Some(error),
            Self::Removed { .. } | Self::RunTooLong { .. } | Self::Replaced { .. } => None,
        }
    }
}

impl From<std::io::Error> for FollowError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Why a [ChainFollower] gives nothing more, whatever is written ([ChainFollower::ended]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ended {
    /// As [FollowError::RunTooLong] says.
    RunTooLong { offset: u64 },
    /// As [FollowError::Replaced] says.
    Replaced { piece: u64 },
}

impl Ended {
    /// What `error` ends the chain with; None for one a follower goes on after.
    fn by(error: &FollowError) -> Option<Self> {
        match error {
            FollowError::RunTooLong { offset } => Some(Self::RunTooLong { offset: *offset }),
            FollowError::Replaced { piece } => Some(Self::Replaced { piece: *piece }),
            FollowError::Io(_)
            | FollowError::Definitions { .. }
            | FollowError::Track { .. }
            | FollowError::Removed { .. } => None,
        }
    }
}

impl From<Ended> for FollowError {
    fn from(why: Ended) -> Self {
        match why {
            Ended::RunTooLong { offset } => Self::RunTooLong { offset },
            Ended::Replaced { piece } => Self::Replaced { piece },
        }
    }
}

/// Whether a [ChainFollower] reads on.
#[derive(Copy, Clone, Debug)]
enum Course {
    On,
    /// The blocks queued are the last ones; then the error is told.
    Ending(Ended),
    /// The error was told.
    Over(Ended),
}

/// Follows a chain in a directory (or one file) while a writer in any process writes it; see the [module
/// docs](self). `F` is what it reads the files through.
pub struct ChainFollower<F: ChainFiles = LocalChain> {
    files: F,
    /// [FollowOptions::poll]
    poll: Duration,
    /// The piece read now; None until one is there.
    piece: Option<u64>,
    /// The piece's file: the walk and the blocks held back are read through it
    file: Option<F::File>,
    /// Where the walk of the piece goes on.
    point: WalkPoint,
    /// What lies before `point`; None at the piece's start.
    last: Option<Last>,
    /// The piece to go on at once the blocks queued are handed out: the walk read the tail that names it
    next: Option<u64>,
    defs: Definitions,
    /// Blocks of `piece` read and not yet handed out, in file order.
    ready: VecDeque<Ready>,
    /// A file opened whose check failed to read: dropped, it would take back bytes it asked for
    unchecked: Option<(u64, F::File)>,
    /// The last block read is the tail of a close that names no next piece.
    closed: bool,
    /// Why the last walk stopped short of the end of its file.
    stopped: Option<Cut>,
    course: Course,
    /// The owner the newest piece head read names
    owner: Option<OwnerId>,
    wake: Wake<F::Wake>,
}

impl ChainFollower {
    /// Follow the chain at `path`: its directory, or with [PieceTapes::One] its file. Nothing needs to be there yet.
    ///
    /// The files are watched from the first wait on: a follower only read with [Self::try_next] holds no inotify
    /// instance, of which a user has few (128 by default on Linux).
    pub fn new(path: &Path, options: FollowOptions) -> Result<Self, FollowError> {
        Self::over(
            LocalChain::new(path, options.tapes),
            options.start,
            options.poll,
        )
    }

    /// Follow the chain at `path` as [Self::new] does, from `from` on: blocks before it are not handed out, and the
    /// definitions they carry are held from the start. `options.start` is not read.
    pub fn from_checkpoint(
        path: &Path,
        options: FollowOptions,
        from: FollowFrom,
    ) -> Result<Self, FollowError> {
        Self::over_from(LocalChain::new(path, options.tapes), from, options.poll)
    }
}

impl<F: ChainFiles> ChainFollower<F> {
    /// Follow the chain of `files`, looking again after `poll` at most. Nothing needs to be there yet.
    ///
    /// With [FollowStart::End] it reads the newest piece first, and an error of that is returned: files that give
    /// [ErrorKind::WouldBlock] are to be followed from another start.
    pub fn over(files: F, start: FollowStart, poll: Duration) -> Result<Self, FollowError> {
        let mut f = Self {
            files,
            poll,
            piece: None,
            file: None,
            point: WalkPoint::start(Medium::File),
            last: None,
            next: None,
            defs: Definitions::new(),
            ready: VecDeque::new(),
            unchecked: None,
            closed: false,
            stopped: None,
            course: Course::On,
            owner: None,
            wake: Wake::new(),
        };
        match start {
            FollowStart::First => {}
            FollowStart::Newest => f.piece = f.newest()?,
            FollowStart::End => {
                f.piece = f.newest()?;
                loop {
                    match f.read_more() {
                        // none of its blocks would have been handed out
                        Err(FollowError::Removed { .. }) => continue,
                        read => read?,
                    }
                    // the definitions of the blocks there now are taken; definitions that don't hold are passed over
                    let mut is_at_end = true;
                    loop {
                        match f.pop_ready() {
                            Ok(Some(_)) | Err(FollowError::Definitions { .. }) => is_at_end = false,
                            Ok(None) => break,
                            Err(e) => return Err(e),
                        }
                    }
                    if is_at_end && f.next.is_none() {
                        break;
                    }
                }
            }
        }
        Ok(f)
    }

    /// Follow the chain of `files` as [Self::over] does, from `from` on, as [ChainFollower::from_checkpoint] says.
    ///
    /// Nothing is read yet: the first call checks that the file holds the last block before `from`.
    pub fn over_from(files: F, from: FollowFrom, poll: Duration) -> Result<Self, FollowError> {
        let mut f = Self::over(files, FollowStart::First, poll)?;
        f.piece = Some(from.piece);
        f.point = from.point;
        f.last = Some(from.last);
        f.defs = from.defs;
        f.owner = from.owner;
        f.closed = from.closed;
        Ok(f)
    }

    /// The next block when one is there now, else None; never waits. After an error the next call goes on, as the
    /// [module docs](self#errors) say.
    pub fn try_next(&mut self) -> Result<Option<Followed>, FollowError> {
        if self.ready.is_empty()
            && matches!(self.course, Course::On)
            && let Err(e) = self.read_more()
        {
            if let Some(why) = Ended::by(&e) {
                self.course = Course::Ending(why);
            } else if self.ready.is_empty() || !may_come(&e) {
                // the blocks before bytes that did not come yet go first; the next read meets the error again
                return Err(e);
            }
        }
        match self.pop_ready() {
            Ok(None) => {}
            Err(e) if let Some(why) = Ended::by(&e) => {
                self.ready.clear();
                self.course = Course::Ending(why);
            }
            given => return given,
        }
        if let Course::Ending(why) = self.course {
            self.course = Course::Over(why);
            return Err(why.into());
        }
        Ok(None)
    }

    /// What a wait returns now, if anything: the next block, or None at the end of a chain closed or ended. Bytes on
    /// their way ([ErrorKind::WouldBlock]) are waited for as a block not yet written is.
    fn look(&mut self) -> Result<ControlFlow<Option<Followed>>, FollowError> {
        match self.try_next() {
            Ok(None) if !self.closed && self.ended().is_none() => Ok(ControlFlow::Continue(())),
            Ok(found) => Ok(ControlFlow::Break(found)),
            Err(FollowError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                Ok(ControlFlow::Continue(()))
            }
            Err(e) => Err(e),
        }
    }

    /// The next block, waiting for it as long as it takes; None once the chain is closed and nothing follows the
    /// close, or the chain [ended](Self::ended). (A writer may still write on after a close; a later call reads on.)
    pub fn wait_next(&mut self) -> Result<Option<Followed>, FollowError> {
        loop {
            if let ControlFlow::Break(found) = self.look()? {
                return Ok(found);
            }
            if self.wake.is_new(&self.files) {
                continue;
            }
            self.wake.wait(&self.files, self.poll);
        }
    }

    /// [Self::wait_next] as a future, for a task.
    ///
    /// A thread of the follower's own waits for the files to change and wakes the task: no runtime is needed, and
    /// none is blocked. Dropped while it waits, it takes nothing: a timeout of the caller's runtime bounds the wait,
    /// as [Self::wait_next_for] does for a thread.
    pub async fn wait_next_async(&mut self) -> Result<Option<Followed>, FollowError> {
        loop {
            if let ControlFlow::Break(found) = self.look()? {
                return Ok(found);
            }
            if self.wake.is_new(&self.files) {
                continue;
            }
            self.wake.changed(self.poll).await?;
        }
    }

    /// The next block, waiting for it `timeout` at most; None when none came, or the chain is closed or
    /// [ended](Self::ended).
    pub fn wait_next_for(&mut self, timeout: Duration) -> Result<Option<Followed>, FollowError> {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            if let ControlFlow::Break(found) = self.look()? {
                return Ok(found);
            }
            let left = deadline.and_then(|d| d.checked_duration_since(Instant::now()));
            let Some(left) = left.filter(|l| !l.is_zero()) else {
                return Ok(None);
            };
            if self.wake.is_new(&self.files) {
                continue;
            }
            self.wake.wait(&self.files, left.min(self.poll));
        }
    }

    /// Follow the items of the track of id `id` from here on, whoever owns it ([TrackItems]).
    pub fn track(self, id: ww_tape::TrackId) -> TrackFollower<F> {
        TrackFollower::new(self, TrackItems::new(id))
    }

    /// Follow the items of the track of id `id` and owner `owner` ([TrackItems::owned]): in a chain several owners
    /// write, the chunks of another owner's track of the same id are passed over.
    ///
    /// A track defined with an owner of all zeros is its piece's owner's, so `track_of(id, OwnerId::NONE)` follows
    /// it only in a chain whose pieces name [OwnerId::NONE]; on an owned chain, give the chain's owner.
    pub fn track_of(self, id: ww_tape::TrackId, owner: ww_tape::OwnerId) -> TrackFollower<F> {
        TrackFollower::new(self, TrackItems::owned(id, owner))
    }

    /// The definitions the blocks handed out so far carry (and with [FollowStart::End] those of the piece before).
    pub fn definitions(&self) -> &Definitions {
        &self.defs
    }

    /// The owner the newest piece head read names ([ww_tape::PieceIdent::owner]), also one read before the blocks
    /// handed out ([FollowStart::End]); None before the first.
    pub fn owner(&self) -> Option<OwnerId> {
        self.owner
    }

    /// The piece read now; None while there is none.
    pub fn piece(&self) -> Option<u64> {
        self.piece
    }

    /// Whether the last block read is the tail of a close that names no next piece: the chain is closed, unless a
    /// writer writes on.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Why the last read stopped short of the end of the file: [Cut::Truncated] while a writer writes a block, or
    /// at a torn end a resume will cut back; another cut at damage a writer won't write past. None when it read to
    /// the end, or as many blocks as a look reads at once.
    pub fn stopped(&self) -> Option<Cut> {
        self.stopped
    }

    /// Why the follower gives nothing more, whatever is written: the error that said so, told once. None while it reads
    /// on.
    pub fn ended(&self) -> Option<Ended> {
        match self.course {
            Course::Over(why) => Some(why),
            Course::On | Course::Ending(_) => None,
        }
    }

    /// Whether a change of the files wakes a wait (inotify), or only the poll interval does. Asked before the first
    /// wait, it makes the watch that wait would make.
    pub fn is_woken(&self) -> bool {
        self.wake.watches(&self.files)
    }

    /// A handle that waits for the chain's files to change without the follower: a watch of its own.
    ///
    /// A thread waits in its `wait` ([FollowWake::wait] for the files of this machine) while another holds the
    /// follower, then reads with [Self::try_next]. A change after this returns, and before or during a wait, ends that
    /// wait. So a reader that waits with the handle after a [Self::try_next] that found nothing misses no write.
    pub fn wake(&self) -> F::Wake {
        self.files.wake()
    }

    fn newest(&self) -> Result<Option<u64>, FollowError> {
        Ok(self.files.pieces()?.last().copied())
    }

    /// The open file of piece `piece`, or where there is none or it was replaced, the one there now ([Self::open]).
    fn opened(&mut self, piece: u64) -> Result<F::File, FollowError> {
        match self.file.take() {
            Some(file) if !file.is_replaced() => Ok(file),
            _ => self.open(piece),
        }
    }

    /// Open piece `piece` to read on from the point, and see that the last block before the point is in it.
    fn open(&mut self, piece: u64) -> Result<F::File, FollowError> {
        let file = match self.unchecked.take() {
            Some((p, f)) if p == piece && !f.is_replaced() => f,
            _ => self.files.open(piece)?,
        };
        if let Some(last) = self.last
            && let Err(e) = last.check(&file, piece)
        {
            if matches!(e, FollowError::Io(_)) {
                self.unchecked = Some((piece, file));
            }
            return Err(e);
        }
        Ok(file)
    }

    /// Go on at the start of piece `piece`.
    fn begin(&mut self, piece: u64) {
        self.piece = Some(piece);
        self.file = None;
        self.unchecked = None;
        self.point = WalkPoint::start(Medium::File);
        self.last = None;
        self.next = None;
        self.ready.clear();
    }

    /// Piece `piece` is not there: when it was removed before the walk got through it (a trim of the oldest pieces),
    /// the walk goes on at the first piece there. False when there is none after it: one not yet made is waited for.
    fn pass_over(&mut self, piece: u64) -> Result<bool, FollowError> {
        let first = self.files.pieces()?.first().copied();
        let Some(first) = first.filter(|first| *first > piece) else {
            return Ok(false);
        };
        if self.files.tapes() == PieceTapes::One {
            return Ok(false);
        }
        self.begin(first);
        Ok(true)
    }

    /// Read the blocks that came since the last read into `ready`, which is empty: those of one piece, the next one
    /// once the last read came to a tail that names it.
    fn read_more(&mut self) -> Result<(), FollowError> {
        if let Some(next) = self.next {
            self.begin(next);
        }
        loop {
            if self.piece.is_none() {
                self.piece = self.files.pieces()?.first().copied();
            }
            let Some(piece) = self.piece else {
                return Ok(());
            };
            let walked = self.opened(piece).and_then(|file| {
                let walked = self.walk(piece, &file);
                self.file = Some(file);
                walked
            });
            match walked {
                Ok(next) => {
                    self.next = next.filter(|_| self.files.tapes() == PieceTapes::Each);
                    return Ok(());
                }
                Err(FollowError::Io(e)) if e.kind() == ErrorKind::NotFound => {
                    if !self.ready.is_empty() {
                        // those held back are read through the open file; the next read meets the error again
                        return Ok(());
                    }
                    self.file = None;
                    let was_read = self.last.is_some();
                    if !self.pass_over(piece)? {
                        return Ok(());
                    }
                    if was_read {
                        return Err(FollowError::Removed { piece });
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Walk `file` of piece `piece` from the point on; the next piece's seq when a tail naming one ended the walk.
    ///
    /// A block a resume may still take back ([held_back]) is handed out with the block it waits for; until that
    /// block checks, the point stays before it and the next walk reads it again. Of a held block only its place is
    /// kept, at most [RUN_BLOCKS_MAX] of them: its bytes are read again once the block it waits for checks.
    fn walk(&mut self, piece: u64, file: &F::File) -> Result<Option<u64>, FollowError> {
        let mut walk = FileBlocks::resume(ReadFrom::new(file, self.point.offset()), self.point);
        self.stopped = None;
        let mut held: Vec<Held> = Vec::new();
        // the bytes of the blocks queued
        let mut queued = 0usize;
        // after damage: the blocks of a group without a start up to the first unmarked one are dropped, as a scan
        // drops them
        let mut after_damage = false;
        // the marks of the block before, for the rule a reader and a resume keep ([ww_tape::group_marks])
        let mut prev: Option<Marks> = None;
        while let Some(next) = walk.next_block() {
            let bytes = match next {
                Ok(b) if b.is_intact() => b.bytes().to_vec(),
                // a Prefix walk hands out no damaged chunk; were it to, it would not be handed on
                Ok(_) => break,
                Err(FileError::Io(e)) => return Err(e.into()),
                Err(FileError::Cut { why, .. }) => {
                    self.stopped = Some(why);
                    break;
                }
                // damage: a block of a group that doesn't read takes the whole group with it
                Err(
                    FileError::Gap { .. } | FileError::Bad { .. } | FileError::Truncated { .. },
                ) => {
                    held.retain(|h| !h.group);
                    after_damage = true;
                    prev = None;
                    continue;
                }
                // a block stepped over, a later copy that comes next: the walk goes on
                Err(_) => continue,
            };
            let offset = walk.offset();
            let Ok(block) = BlockBuf::new(bytes) else {
                break;
            };
            let Some(point) = walk.point() else {
                break;
            };
            let flags = block.block().flags;
            let marks = block
                .block()
                .kind
                .holds_records()
                .then(|| Marks::of_puts(flags))
                .flatten();
            // marks that break a group drop it as damage does
            if link(prev, marks) == Link::Breaks {
                held.retain(|h| !h.group);
                after_damage = true;
            }
            prev = marks;
            if after_damage && flags & FLAG_GROUP != 0 && flags & FLAG_GROUP_START == 0 {
                after_damage = flags & FLAG_WITH_NEXT != 0;
                continue;
            }
            after_damage = false;
            if held_back(&block) {
                if held.len() >= RUN_BLOCKS_MAX.saturating_sub(1) {
                    let start = held.first().map_or(offset, |h| h.offset);
                    return Err(FollowError::RunTooLong { offset: start });
                }
                held.push(Held::of(offset, &block));
                continue;
            }
            self.point = point;
            let handed = Held::of(offset, &block);
            let mut whole = held.iter().rev().filter(|h| !h.may_be_sealed);
            let kept = Data::of(offset, &block)
                .or_else(|| whole.find(|h| h.is_data).map(|h| Data::read(*h, None)))
                .or_else(|| self.last.and_then(|last| last.kept));
            self.last = Some(Last {
                block: handed,
                head: match handed.kind {
                    BlockKind::PieceHead => Some(handed),
                    _ => self.last.and_then(|last| last.head),
                },
                kept,
            });
            for h in held.drain(..) {
                self.ready.push_back(Ready::Again(h));
            }
            queued = queued.saturating_add(block.bytes().len());
            if let Some(next_piece) = self.queue(piece, offset, block) {
                return Ok(Some(next_piece));
            }
            if queued >= QUEUE_BYTES_MAX {
                break;
            }
        }
        Ok(None)
    }

    /// Note a close or a tail of `block` at `offset` of `piece` and queue it; the next piece's seq when it is a tail
    /// naming one. Its definitions are taken as it is handed out ([Self::pop_ready]).
    fn queue(&mut self, piece: u64, offset: u64, block: BlockBuf) -> Option<u64> {
        self.closed = false;
        let mut next_piece = None;
        let b = block.block();
        match b.kind {
            BlockKind::PieceHead => {
                if let Ok(h) = PieceHeadBlock::read(&b) {
                    self.owner = Some(h.head().ident.owner);
                }
            }
            BlockKind::Tail => match Tail::read(block.bytes()).map(|t| t.next) {
                Ok(Some(_)) => next_piece = piece.checked_add(1),
                Ok(None) => self.closed = true,
                Err(_) => {}
            },
            _ => {}
        }
        self.ready.push_back(Ready::Block(Followed {
            piece,
            offset,
            block,
        }));
        next_piece
    }

    /// The next block queued, a held one read again, its definitions taken: an error in them is returned first and
    /// the block on the next call.
    fn pop_ready(&mut self) -> Result<Option<Followed>, FollowError> {
        let f = match self.ready.pop_front() {
            None => return Ok(None),
            Some(Ready::Taken(f)) => return Ok(Some(f)),
            Some(Ready::Block(f)) => f,
            Some(Ready::Again(held)) => match self.read_again(held) {
                Ok(f) => f,
                Err(e) => {
                    // the next call reads it again, unless its piece is gone
                    self.ready.push_front(Ready::Again(held));
                    return Err(self.or_removed(e)?);
                }
            },
        };
        if let Err(error) = self.take_definitions(&f.block) {
            let offset = f.offset;
            self.ready.push_front(Ready::Taken(f));
            return Err(FollowError::Definitions { offset, error });
        }
        Ok(Some(f))
    }

    /// Take the definitions `block` carries.
    fn take_definitions(&mut self, block: &BlockBuf) -> Result<(), DescribeError> {
        let b = block.block();
        if !matches!(b.kind, BlockKind::Records | BlockKind::CodedRecords) {
            return Ok(());
        }
        let mut buf = Vec::new();
        let d = b.decode(&mut buf).map_err(DescribeError::Block)?;
        match d.first_track() {
            Some(RecordTrack::Definitions) => self.defs.take_block(&d).map(drop),
            _ => Ok(()),
        }
    }

    /// The held block `held` of the piece read now, read again through its open file: an error when another block lies
    /// there now.
    fn read_again(&mut self, held: Held) -> Result<Followed, FollowError> {
        // what is queued is of the piece read now
        let piece = self.piece.unwrap_or_default();
        let file = self.opened(piece)?;
        let read = read_same(&file, piece, held);
        self.file = Some(file);
        Ok(Followed {
            piece,
            offset: held.offset,
            block: read?,
        })
    }

    /// `error` of a read of the piece read now, or [FollowError::Removed] when its file is gone and the walk went on at
    /// a later piece.
    fn or_removed(&mut self, error: FollowError) -> Result<FollowError, FollowError> {
        let is_gone = matches!(&error, FollowError::Io(e) if e.kind() == ErrorKind::NotFound);
        let Some(piece) = self.piece.filter(|_| is_gone) else {
            return Ok(error);
        };
        if self.pass_over(piece)? {
            return Ok(FollowError::Removed { piece });
        }
        Ok(error)
    }
}

/// Whether `error` is of bytes that did not come yet: the same read may work later.
fn may_come(error: &FollowError) -> bool {
    matches!(error, FollowError::Io(e) if matches!(
        e.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::NotConnected
    ))
}

/// What a [ChainFollower] queued to hand out.
#[derive(Debug)]
enum Ready {
    /// A block read whole
    Block(Followed),
    /// A block whose definitions were taken already
    Taken(Followed),
    /// A block held back until the block it belongs with checked: its place, its bytes read again
    Again(Held),
}

/// A block a follower holds back ([held_back]): where it lies and what it was, its bytes read again when it is handed
/// out.
#[derive(Copy, Clone, Debug)]
struct Held {
    offset: u64,
    len: usize,
    /// Whether it is a block of a group of puts ([FLAG_GROUP])
    group: bool,
    /// Its number in its session: with the session, which block it is, also after a seal
    seq: u64,
    session: SessionTag,
    kind: BlockKind,
    crc: u32,
    /// Whether a seal writes it again, with other checks
    may_be_sealed: bool,
    /// Whether it holds data: no hashes, and no definitions, of which each recording of a setup writes the same
    is_data: bool,
}

impl Held {
    fn of(offset: u64, block: &BlockBuf) -> Self {
        let b = block.block();
        // a seal gives such a chunk its CRCs
        let is_unchecked = b.flags & FLAG_PAYLOAD_UNCHECKED != 0;
        Self {
            offset,
            len: block.bytes().len(),
            group: b.flags & FLAG_GROUP != 0,
            seq: b.seq,
            session: b.session,
            kind: b.kind,
            crc: b.crc(),
            may_be_sealed: is_unchecked || is_hashing(b.kind),
            is_data: !is_hashing(b.kind) && b.first_track() != Some(RecordTrack::Definitions),
        }
    }

    /// Whether `found`, a block of its number and session where it lay, has its CRC, or may differ: one a seal writes again,
    /// where the file `is_sealed` since.
    fn holds(&self, found: &BlockBuf, is_sealed: bool) -> bool {
        found.block().crc() == self.crc || (is_sealed && self.may_be_sealed)
    }

    /// Whether `found`, which lies where this block lay, is this block, sealed since or not.
    fn is(&self, found: &Self) -> bool {
        (self.kind, self.seq, self.session) == (found.kind, found.seq, found.session)
            && (self.crc == found.crc || self.may_be_sealed)
    }
}

/// Whether a seal makes the blocks of `kind` anew: those that hold the hashes of blocks before them
/// ([TapeWriter::seal_on](ww_tape::TapeWriter::seal_on)).
fn is_hashing(kind: BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::PieceHead
            | BlockKind::AppendHead
            | BlockKind::Index
            | BlockKind::CloseSummary
            | BlockKind::Close
            | BlockKind::Tail
    )
}

/// What a follower knows of the bytes before the point it reads on from, to tell whether a file holds them.
#[derive(Copy, Clone, Debug)]
struct Last {
    /// The last block
    block: Held,
    /// The head of the piece it is in; None where that is not read
    head: Option<Held>,
    /// The newest block of data, or one near it where an index gave it; None before the first
    kept: Option<Data>,
}

/// A block of data, known again by all it holds.
#[derive(Copy, Clone, Debug)]
struct Data {
    offset: u64,
    len: usize,
    known: Known,
    /// The last block holds its hash ([names]): where that one is as it was, so is this one
    is_named: bool,
}

/// What a block of data is known by.
#[derive(Copy, Clone, Debug)]
enum Known {
    /// The block read, and the CRC-32C of the payload of a chunk whose own CRC leaves it out: a seal keeps the payload
    Block(Held, Option<u32>),
    /// The unit hash of a chunk, as its index entry holds it
    Unit(UnitHash),
}

impl Data {
    /// The block read at `offset`; None for one that holds no data.
    fn of(offset: u64, block: &BlockBuf) -> Option<Self> {
        let held = Held::of(offset, block);
        let payload = || held.may_be_sealed.then(|| payload_crc(block)).flatten();
        held.is_data.then(|| Self::read(held, payload()))
    }

    /// `block`, a block of data, with the CRC of its payload where its own leaves that out.
    fn read(block: Held, payload: Option<u32>) -> Self {
        Self {
            offset: block.offset,
            len: block.len,
            known: Known::Block(block, payload),
            is_named: false,
        }
    }

    /// See that `file`, the file of piece `piece`, holds it, as it was or, where `is_sealed`, sealed since.
    fn check<F: FollowedFile>(
        &self,
        file: &F,
        piece: u64,
        is_sealed: bool,
    ) -> Result<(), FollowError> {
        let is_same = match self.known {
            Known::Block(held, payload) => {
                let found = read_same(file, piece, held)?;
                held.holds(&found, is_sealed)
                    && (payload.is_none() || payload_crc(&found) == payload)
            }
            Known::Unit(unit) => {
                let found = read_there(file, piece, self.offset, self.len)?;
                found
                    .block()
                    .chunk()
                    .is_some_and(|c| TrackHash::chunk_unit(&c, &payload_hash(c.payload())) == unit)
            }
        };
        if is_same {
            Ok(())
        } else {
            Err(FollowError::Replaced { piece })
        }
    }
}

/// The CRC-32C of the payload of chunk `block`; None for a block that is no chunk.
fn payload_crc(block: &BlockBuf) -> Option<u32> {
    block.block().chunk().map(|c| Crc32c.checksum(c.payload()))
}

impl Last {
    /// See that `file`, the file of piece `piece`, holds it, as it was or sealed since.
    ///
    /// A number and a session don't tell two recordings apart: a chain's first session is made from its owner and its
    /// number, so the same recorder gives each the same.
    fn check<F: FollowedFile>(&self, file: &F, piece: u64) -> Result<(), FollowError> {
        let replaced = Err(FollowError::Replaced { piece });
        let mut is_sealed = false;
        if let Some(head) = self.head {
            let found = read_same(file, piece, head)?;
            is_sealed = found.block().crc() != head.crc;
            // a seal writes the head last, and names the highest level in it
            let is_full = PieceHeadBlock::read(&found.block())
                .is_ok_and(|h| h.head().integrity == Integrity::Full);
            if is_sealed && !is_full {
                return replaced;
            }
        }
        // blocks a seal wrote again say little: without one of data nothing proves the recording
        if is_sealed && self.kept.is_none() {
            return replaced;
        }
        let found = read_same(file, piece, self.block)?;
        if !self.block.holds(&found, is_sealed) {
            return replaced;
        }
        match self.kept {
            Some(data) if is_sealed || !data.is_named => data.check(file, piece, is_sealed),
            _ => Ok(()),
        }
    }
}

/// The block `held` of `file`, the file of piece `piece`, read again: [FollowError::Replaced] when another block lies
/// there now, or none.
///
/// Its session, seq and CRC say which block it is; the CRC only of a block no seal writes again with other checks.
fn read_same<F: FollowedFile>(file: &F, piece: u64, held: Held) -> Result<BlockBuf, FollowError> {
    let found = read_there(file, piece, held.offset, held.len)?;
    if held.is(&Held::of(held.offset, &found)) {
        Ok(found)
    } else {
        Err(FollowError::Replaced { piece })
    }
}

/// The block of `len` bytes at `offset` of `file`, the file of piece `piece`: [FollowError::Replaced] when none lies there.
fn read_there<F: FollowedFile>(
    file: &F,
    piece: u64,
    offset: u64,
    len: usize,
) -> Result<BlockBuf, FollowError> {
    let mut bytes = vec![0u8; len];
    let mut rd = ReadFrom::new(file, offset);
    let mut have = 0usize;
    // not read_exact: an error of the read is no end of the file, whatever its kind
    while let Some(rest) = bytes.get_mut(have..).filter(|rest| !rest.is_empty()) {
        match rd.read(rest)? {
            0 => return Err(FollowError::Replaced { piece }),
            n => have = have.saturating_add(n),
        }
    }
    BlockBuf::new(bytes)
        .ok()
        .ok_or(FollowError::Replaced { piece })
}

/// Whether a resume after a crash right after `block` takes it back ([TapeWriter::resume_on]): puts that belong with
/// the block after them ([FLAG_WITH_NEXT]), and what ends a piece before its tail (a close summary, a
/// final index, a close).
///
/// [TapeWriter::resume_on]: ww_tape::TapeWriter::resume_on
fn held_back(block: &BlockBuf) -> bool {
    let b = block.block();
    if b.flags & FLAG_WITH_NEXT != 0 {
        return true;
    }
    match b.kind {
        BlockKind::CloseSummary | BlockKind::Close => true,
        BlockKind::Index => IndexBlock::read(&b).is_ok_and(|ix| ix.kind() == IndexKind::Final),
        _ => false,
    }
}

/// `n` as a u64, which holds every usize.
pub(crate) fn wide(n: usize) -> u64 {
    const { assert!(usize::BITS <= u64::BITS, "a usize fits a u64") };
    #[expect(clippy::as_conversions, reason = "a usize fits a u64, asserted above")]
    let w = n as u64;
    w
}
