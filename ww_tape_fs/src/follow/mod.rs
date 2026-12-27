//! Following a chain while another process writes it: [ChainFollower] hands out each block once it checks, piece
//! after piece.
//!
//! A follower reads the piece being written by its valid prefix ([FileBlocks]) and remembers where that prefix ends
//! ([WalkPoint]). When the file grows it reads on from there; what it read past the point and didn't hand out (a
//! block the writer is still writing, or a torn end a crash left) is read again. A writer that resumes after a crash
//! cuts back that torn end, and the blocks that wait for one after them: puts that belong with the next block, and a
//! piece's end before its tail. The follower holds such blocks back until the block they wait for checks, then hands
//! them out with it. So it never hands out a block that doesn't check, and never one that a resume took back, and a
//! group of puts ([TapeWriter::put_group](ww_tape::TapeWriter::put_group)) or a unit of chunks reaches its reader
//! whole. Of a held block it keeps only the place, at most [RUN_BLOCKS_MAX] of them, and reads its bytes again as it
//! hands it out; it takes the definitions a block carries as it hands the block out. A group of puts with a block
//! that doesn't read it hands out none of, as a scan drops it ([FLAG_GROUP]).
//!
//! At the tail of a piece whose close names a next piece, the follower moves to the next piece's file
//! ([crate::piece_name]); in a chain of one file ([PieceTapes::One]) the next piece follows in the same file. A piece
//! closed and written on again ([append](ww_tape::piece)) reads on after its tail. A next piece removed before the
//! follower reached it (the oldest trimmed, [PieceChain::remove](ww_tape::PieceChain::remove)) is passed over: the
//! walk goes on at the first piece file there. It holds the definitions the
//! blocks carry ([ChainFollower::definitions]), so a reader decodes what it hands out ([TrackFollower]).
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
//! new bytes. The follower goes on in the new file when the last block it read lies there unchanged. Else what it
//! handed out is of no use there, and it says so ([FollowError::Replaced]).

mod files;
mod merge;
mod track;
mod wake;

use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

use ww_tape::group_marks::{Link, Marks, link};
use ww_tape::index::{IndexBlock, IndexKind};
use ww_tape::piece::{PieceHeadBlock, Tail};
use ww_tape::{
    BlockBuf, BlockKind, ByteSource, Cut, Definitions, DescribeError, FLAG_GROUP, FLAG_GROUP_START,
    FLAG_WITH_NEXT, FileBlocks, FileError, Medium, OwnerId, PieceTapes, RUN_BLOCKS_MAX, ReadError,
    RecordTrack, SessionTag, TapeReader, WalkPoint,
};

pub use files::{ChainFiles, ChainWake, FollowedFile, LocalChain, TaskWake};
pub use merge::{Merged, TimeMerge};
pub use track::{SeriesSamples, TrackError, TrackFollower, TrackItem, TrackItems};

pub use wake::FollowWake;

use files::ReadFrom;
use wake::Wake;

/// Default of [FollowOptions::poll].
pub const POLL_DEFAULT: Duration = Duration::from_millis(100);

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
#[derive(Clone, Debug)]
pub struct FollowFrom {
    piece: u64,
    point: WalkPoint,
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

impl FollowFrom {
    /// Right after the newest checkpoint of piece `i` of `reader`, whose file is piece file `seq` (0 with
    /// [PieceTapes::One]). None when the piece wasn't found by a checkpoint, or a block of the definitions in force
    /// there doesn't read: a follower then starts at the piece's first block.
    pub fn checkpoint<S: ByteSource>(
        reader: &TapeReader<S>,
        i: usize,
        seq: u64,
    ) -> Result<Option<Self>, ReadError<S::Error>> {
        let Some(info) = reader.pieces().get(i) else {
            return Ok(None);
        };
        let Some(point) = info.after_checkpoint() else {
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
            defs,
            owner,
            closed: false,
        }))
    }

    /// Right after the close of piece `i` of `reader`, a chain in one file ([PieceTapes::One]): at the next piece's
    /// head, holding the definitions in force at the piece's end, as a follower from the first block holds them there.
    /// None when the piece wasn't found with its tail, or a block of those definitions doesn't read: a follower then
    /// starts at an older point. A piece just cut has no checkpoint yet: the close before it bounds the walk.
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
        let Some(defs) = held(reader, i, u64::MAX)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            piece: 0,
            point,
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
    /// Reading the chain's directory or a piece file failed; the next call tries again.
    Io(std::io::Error),
    /// The definitions of a block handed out don't hold together with those before (a writer bug or damage): the
    /// block is handed out still, the definitions before it stay.
    Definitions { offset: u64, error: DescribeError },
    /// A chunk of the track a [TrackFollower] follows, at `offset`, didn't decode; the follower reads on after it.
    Track { offset: u64, error: TrackError },
    /// The run of blocks belonging with a block after them ([FLAG_WITH_NEXT]) that starts at `offset` goes on past
    /// [RUN_BLOCKS_MAX] blocks, longer than any writer makes (damage): the follower reads no further.
    RunTooLong { offset: u64 },
    /// The file of piece `piece` was replaced by one that doesn't go on from what was read: nothing more is handed
    /// out. A new follower reads the new file from its start.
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
            Self::RunTooLong { offset } => write!(
                f,
                "the run of blocks belonging with a block after them at byte {offset} is longer than {RUN_BLOCKS_MAX} blocks"
            ),
            Self::Replaced { piece } => {
                write!(f, "the file of piece {piece} was replaced by another")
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
            Self::RunTooLong { .. } | Self::Replaced { .. } => None,
        }
    }
}

impl From<std::io::Error> for FollowError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Follows a chain in a directory (or one file) while a writer in any process writes it; see the [module
/// docs](self). `F` is what it reads the files through.
pub struct ChainFollower<F: ChainFiles = LocalChain> {
    files: F,
    /// [FollowOptions::poll]
    poll: Duration,
    /// The piece read now; None until one is there.
    piece: Option<u64>,
    file: Option<F::File>,
    /// Where the walk of the piece goes on.
    point: WalkPoint,
    /// What lies before `point`.
    last: Last,
    defs: Definitions,
    /// Blocks read and not yet handed out, in file order.
    ready: VecDeque<Ready>,
    /// The piece file held blocks are read again from, by its piece
    again: Option<(u64, F::File)>,
    /// The last block read is the tail of a close that names no next piece.
    closed: bool,
    /// Why the last walk stopped short of the end of its file.
    stopped: Option<Cut>,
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
            last: Last::Reader,
            defs: Definitions::new(),
            ready: VecDeque::new(),
            again: None,
            closed: false,
            stopped: None,
            owner: None,
            wake: Wake::new(),
        };
        match start {
            FollowStart::First => {}
            FollowStart::Newest => f.piece = f.newest()?,
            FollowStart::End => {
                f.piece = f.newest()?;
                f.read_more()?;
                // the definitions of the blocks there now are taken; definitions that don't hold are passed over
                loop {
                    match f.pop_ready() {
                        Ok(Some(_)) | Err(FollowError::Definitions { .. }) => {}
                        Ok(None) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(f)
    }

    /// Follow the chain of `files` as [Self::over] does, from `from` on, as [ChainFollower::from_checkpoint] says.
    pub fn over_from(files: F, from: FollowFrom, poll: Duration) -> Result<Self, FollowError> {
        let mut f = Self::over(files, FollowStart::First, poll)?;
        f.piece = Some(from.piece);
        f.point = from.point;
        f.defs = from.defs;
        f.owner = from.owner;
        f.closed = from.closed;
        Ok(f)
    }

    /// The next block when one is there now, else None; never waits.
    pub fn try_next(&mut self) -> Result<Option<Followed>, FollowError> {
        if self.ready.is_empty()
            && let Err(e) = self.read_more()
            // the blocks before bytes that did not come yet go first; the next read meets the error again
            && !(may_come(&e) && !self.ready.is_empty())
        {
            return Err(e);
        }
        self.pop_ready()
    }

    /// What a wait returns now, if anything: the next block, or None at the end of a closed chain. Bytes on their way
    /// ([ErrorKind::WouldBlock]) are waited for as a block not yet written is.
    fn look(&mut self) -> Result<ControlFlow<Option<Followed>>, FollowError> {
        match self.try_next() {
            Ok(None) if !self.closed => Ok(ControlFlow::Continue(())),
            Ok(found) => Ok(ControlFlow::Break(found)),
            Err(FollowError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                Ok(ControlFlow::Continue(()))
            }
            Err(e) => Err(e),
        }
    }

    /// The next block, waiting for it as long as it takes; None once the chain is closed and nothing follows the
    /// close. (A writer may still write on after a close; a later call reads on.)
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

    /// The next block, waiting for it `timeout` at most; None when none came, or the chain is closed.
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
    /// the end.
    pub fn stopped(&self) -> Option<Cut> {
        self.stopped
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

    /// Open piece `piece` to read on from the point, and see that what was read before the point is in it.
    fn open(&mut self, piece: u64) -> Result<F::File, FollowError> {
        let file = self.files.open(piece)?;
        if self.point.offset() == 0 {
            return Ok(file);
        }
        match self.last {
            Last::Reader => self.last = Last::Unknown,
            Last::Unknown => return Err(FollowError::Replaced { piece }),
            Last::Block(last) => {
                let there = match read_block(&file, last) {
                    Err(FollowError::Io(e))
                        if matches!(
                            e.kind(),
                            ErrorKind::InvalidData | ErrorKind::UnexpectedEof
                        ) =>
                    {
                        return Err(FollowError::Replaced { piece });
                    }
                    read => read?,
                };
                // not its CRC: a seal writes a new one over the same block
                let there = Held::of(last.offset, &there);
                if (there.seq, there.session) != (last.seq, last.session) {
                    return Err(FollowError::Replaced { piece });
                }
            }
        }
        Ok(file)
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
        self.piece = Some(first);
        self.point = WalkPoint::start(Medium::File);
        Ok(true)
    }

    /// Read the blocks that came since the last read into `ready`, moving on to the next piece at a tail that names
    /// one.
    fn read_more(&mut self) -> Result<(), FollowError> {
        loop {
            if self.piece.is_none() {
                self.piece = self.files.pieces()?.first().copied();
            }
            let Some(piece) = self.piece else {
                return Ok(());
            };
            let open = self.file.take().filter(|f| !f.is_replaced());
            let walked = match open.map_or_else(|| self.open(piece), Ok) {
                Ok(file) => {
                    let walked = self.walk(piece, &file);
                    self.file = Some(file);
                    walked
                }
                Err(e) => Err(e),
            };
            match walked {
                Ok(Some(next)) if self.files.tapes() == PieceTapes::Each => {
                    self.piece = Some(next);
                    self.file = None;
                    self.point = WalkPoint::start(Medium::File);
                }
                Ok(_) => return Ok(()),
                Err(FollowError::Io(e)) if e.kind() == ErrorKind::NotFound => {
                    self.file = None;
                    if !self.pass_over(piece)? {
                        return Ok(());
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
            self.last = Last::Block(Held::of(offset, &block));
            for h in held.drain(..) {
                self.ready.push_back(Ready::Again { piece, held: h });
            }
            if let Some(next_piece) = self.queue(piece, offset, block) {
                return Ok(Some(next_piece));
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
            Some(Ready::Again { piece, held }) => match self.read_again(piece, held) {
                Ok(block) => Followed {
                    piece,
                    offset: held.offset,
                    block,
                },
                Err(e) => {
                    if may_come(&e) {
                        self.ready.push_front(Ready::Again { piece, held });
                    }
                    return Err(e);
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

    /// The held block `held` of piece `piece`, read again: an error when other bytes lie there now.
    fn read_again(&mut self, piece: u64, held: Held) -> Result<BlockBuf, FollowError> {
        let file = match self.again.take() {
            Some((p, f)) if p == piece => f,
            _ => self.files.open(piece)?,
        };
        let r = read_held(&file, held);
        self.again = Some((piece, file));
        r
    }
}

/// Whether `error` is of bytes that did not come yet: the same read may work later.
fn may_come(error: &FollowError) -> bool {
    matches!(error, FollowError::Io(e) if matches!(
        e.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::NotConnected
    ))
}

/// What a [ChainFollower] knows of the bytes before the point it reads on from.
#[derive(Copy, Clone, Debug)]
enum Last {
    /// A reader read them ([FollowFrom]), and no file was opened here yet.
    Reader,
    /// A reader read them, in the file opened first.
    Unknown,
    /// This block is the last one read of them.
    Block(Held),
}

/// What a [ChainFollower] queued to hand out.
#[derive(Debug)]
enum Ready {
    /// A block read whole
    Block(Followed),
    /// A block whose definitions were taken already
    Taken(Followed),
    /// A block held back until the block it belongs with checked: its place, its bytes read again
    Again { piece: u64, held: Held },
}

/// A block a follower holds back ([held_back]): where it lies and what it was, its bytes read again when it is handed
/// out.
#[derive(Copy, Clone, Debug)]
struct Held {
    offset: u64,
    len: usize,
    /// Whether it is a block of a group of puts ([FLAG_GROUP])
    group: bool,
    /// Its CRC, the last 4 bytes: bytes read again with another are not this block
    crc: [u8; 4],
    /// Its number in its session: with the session, which block it is, also after a seal
    seq: u64,
    session: SessionTag,
}

impl Held {
    fn of(offset: u64, block: &BlockBuf) -> Self {
        let bytes = block.bytes();
        let mut crc = [0u8; 4];
        if let Some(tail) = bytes.len().checked_sub(4).and_then(|at| bytes.get(at..)) {
            crc.copy_from_slice(tail);
        }
        Self {
            offset,
            len: bytes.len(),
            group: block.block().flags & FLAG_GROUP != 0,
            crc,
            seq: block.block().seq,
            session: block.block().session,
        }
    }
}

/// The block `held` of `file`, read again: an error when other bytes lie there now (damage, or a writer that wrote
/// there since).
fn read_held<F: FollowedFile>(file: &F, held: Held) -> Result<BlockBuf, FollowError> {
    let block = read_block(file, held)?;
    if Held::of(held.offset, &block).crc != held.crc {
        return Err(invalid(format!(
            "the block held at byte {} changed",
            held.offset
        )));
    }
    Ok(block)
}

/// The block of `file` that lies where `held` does.
fn read_block<F: FollowedFile>(file: &F, held: Held) -> Result<BlockBuf, FollowError> {
    let mut bytes = vec![0u8; held.len];
    ReadFrom::new(file, held.offset).read_exact(&mut bytes)?;
    BlockBuf::new(bytes)
        .map_err(|e| invalid(format!("the block held at byte {}: {e}", held.offset)))
}

fn invalid(what: String) -> FollowError {
    FollowError::Io(std::io::Error::new(ErrorKind::InvalidData, what))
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
