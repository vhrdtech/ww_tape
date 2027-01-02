//! [TapeReader]: a tape read by positional reads, without a scan where its index allows.
//!
//! A [ByteSource] is anything with a length that reads bytes at an offset: a byte slice, a file, an HTTP resource read
//! by range requests in a browser. The reader needs no file system and no threads, so it builds for
//! `wasm32-unknown-unknown`.
//!
//! [TapeReader::open] finds the pieces from the end: a good [tail](crate::Tail) gives the piece's start, close and
//! final index, and the previous piece's tail sits just before that start, so concatenated pieces cost one small read
//! each. Such a piece costs three reads: its tail, its close, and the header of the block at its start, which tells a
//! piece that follows an append head. A piece head whose piece the close names is read when first needed
//! ([TapeReader::head]) and kept. A piece without a tail (being written, or cut off by a crash) is found from its newest checkpoint
//! [index](crate::index) block, looked for backwards from the end, and the stretch after that checkpoint is scanned;
//! a piece without any checkpoint is scanned from the start of what is left. Scans stop at the first block that
//! isn't good or belongs to a session that may not start there, as [Recovery::Prefix](crate::Recovery) does, and say where
//! ([PieceInfo::cut]); a stretch the session's data goes on after within the layout's gap is read past
//! ([PieceInfo::gaps]). A raw medium ([Medium::Raw]) is walked forward from its start or a hint instead
//! ([OpenOptions::medium]).
//!
//! Index entries of a closed piece are read when asked for: all of them ([TapeReader::entries]) or one track's
//! ([TapeReader::track_entries]: the final index's head and that track's entries, each checked by its own CRC), or
//! a page at a time ([TapeReader::track_pages], [TapeReader::page_entries]).

use crate::{ItemNum, TrackId};
use alloc::borrow::Cow;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use exact_units::units::Entry;
use exact_units::{Bytes, Count, Ratio64};

use crate::bytes::le_u8;
use crate::chunk::{CHUNK_HEAD_PREFIX, ChunkHead};
use crate::index::{
    HEAD_LEN_PREFIX, INDEX_LEN_MAX, IndexBlock, IndexEntry, IndexError, IndexKind, ListKey,
    TrackList,
};
use crate::piece::rows::{CloseRows, Gathered};
use crate::piece::{
    APPEND_HEAD_LEN, AppendHead, ChainReport, Close, CloseBlock, ContentHash, EndedNumbers,
    HeadLink, HeadStatus, Integrity, OwnerId, PieceHead, PieceHeadBlock, PieceSummary, RemovedHole,
    TAIL_LEN, Tail, TrackHash, TrackRange, TrackStart, UnitHash, Walked, check_chain, payload_hash,
    walk_piece,
};
use crate::series::{EntrySpan, GridFollow, SeriesError, SeriesGrid, SeriesTimeline};
use crate::walk::{Head, SessionState, Verdict, is_free};
use crate::{
    Block, BlockError, BlockKind, GAP_CHECKS_MAX, HEADER_LEN, Layout, MAGIC, MAX_BLOCK_LEN, Medium,
    TrackNum, VERSION, block_len,
};

pub(crate) mod carry;
mod grid;
mod group_walk;
mod index_loss;
mod keys_tick;
mod lost;
mod pages;
pub(crate) mod relist;
mod runs;
mod state;
mod stretches;
mod unknown_final;
mod unlisted;
mod verify;
pub use grid::GridTile;
pub use index_loss::IndexLoss;
pub use keys_tick::{
    CarryCheck, ChainPieces, ChainPiecesError, KeyPlace, KeyRead, KeysAtTick, KeysChanged, Missing,
    MissingWhat, StaleKey,
};
pub use lost::LostStretch;
pub use pages::IndexPage;
pub use state::{
    DefinitionsAt, History, KeySlot, KeysAt, Lookup, Lost, STATE_CACHE_MAX, STATE_READ_MAX,
    StateItem,
};
pub use stretches::VERIFY_STRETCHES_MAX;
pub use verify::VERIFY_LISTS_MAX;

/// Bytes that read at an offset.
pub trait ByteSource {
    type Error: core::fmt::Debug;

    /// Length of the bytes. (Not `len`, so it never shadows a slice's own.)
    fn size(&self) -> Result<u64, Self::Error>;

    /// Fill `buf` from `offset`; the range is within [Self::start] and [Self::size] (the reader checks).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Self::Error>;

    /// Offset of the first byte there is: 0, or where bytes before it were freed (a memory tape whose oldest pieces
    /// were dropped). A reader finds no piece before it.
    fn start(&self) -> Result<u64, Self::Error> {
        Ok(0)
    }

    /// Whether a writer in this process made the bytes and kept them in its memory, so no disk or wire touched them:
    /// a reader with [PayloadCheck::BySource] then skips the CRCs over payloads ([Block::read_unverified]).
    fn trusted(&self) -> bool {
        false
    }
}

/// A read past the end of a byte slice.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OutOfRange;

impl ByteSource for [u8] {
    type Error = OutOfRange;

    fn size(&self) -> Result<u64, OutOfRange> {
        Ok(wide(self.len()))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), OutOfRange> {
        #[expect(
            clippy::map_err_ignore,
            reason = "a TryFromIntError says only that the number is out of range, which this error says"
        )]
        let from = usize::try_from(offset).map_err(|_| OutOfRange)?;
        let src = from
            .checked_add(buf.len())
            .and_then(|to| self.get(from..to))
            .ok_or(OutOfRange)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

impl<S: ByteSource + ?Sized> ByteSource for &S {
    type Error = S::Error;

    fn size(&self) -> Result<u64, S::Error> {
        (**self).size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), S::Error> {
        (**self).read_at(offset, buf)
    }

    fn start(&self) -> Result<u64, S::Error> {
        (**self).start()
    }

    fn trusted(&self) -> bool {
        (**self).trusted()
    }
}

impl ByteSource for Vec<u8> {
    type Error = OutOfRange;

    fn size(&self) -> Result<u64, OutOfRange> {
        Ok(wide(self.len()))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), OutOfRange> {
        self.as_slice().read_at(offset, buf)
    }
}

/// Why a tape can't be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReadError<E> {
    /// The byte source failed.
    Source(E),
    /// An index, close, tail or piece head block is bad where a good one must be.
    Index(IndexError),
    /// The block at `offset` isn't good.
    Block { offset: u64, error: BlockError },
    /// The piece has no close record, so no content hash.
    Unclosed,
    /// No piece has this number: the reader has fewer.
    NoPiece(usize),
    /// The piece at `offset` is of another format version, `found` ([PieceInfo::version]).
    Version { offset: u64, found: u8 },
    /// The series chunk at `offset` doesn't fit its own grid or the chunks next to it.
    Series { offset: u64, error: SeriesError },
    /// The chunk at `offset` starts before `end`, the end of the track's chunk before it: the track's chunks overlap.
    Overlap { offset: u64, end: u64 },
    /// The events chunk at `offset` of track `track_id` starts a monotone relation below the track's chunk before it,
    /// and isn't marked a break ([FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK)): `relation` by its index in the
    /// track's definition, None for the range relation read from the index entries, which don't name it.
    RelationOrder {
        offset: u64,
        track_id: TrackId,
        relation: Option<u16>,
    },
    /// A box query's chunk at `offset` of track `track_id` is of a grid whose layout isn't the box's, or no
    /// definition of its track in force there reads: the box was made for another grid.
    GridLayout { offset: u64, track_id: TrackId },
    /// The series chunk at `offset` of track `track_id` is marked a grid start
    /// ([FLAG_GRID_START](crate::FLAG_GRID_START)) where its grid and scale are its track and tile's chunk's before it
    /// in the piece, or unmarked where they aren't.
    GridStart { offset: u64, track_id: TrackId },
    /// Piece `piece`'s producer states a newer major wire line than this reader reads ([Producer::check_line](
    /// crate::Producer::check_line)): its definitions may have another shape, so no block of it is read.
    WireLine {
        piece: usize,
        error: alloc::boxed::Box<crate::WireLineError>,
    },
}

impl<E: core::fmt::Debug> core::fmt::Display for ReadError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Source(e) => write!(f, "reading the bytes: {e:?}"),
            Self::WireLine { piece, error } => write!(f, "piece {piece}: {error}"),
            Self::Index(e) => write!(f, "index or piece block: {e}"),
            Self::Block { offset, error } => write!(f, "block at byte {offset}: {error}"),
            Self::Unclosed => write!(f, "the piece has no close record"),
            Self::NoPiece(i) => write!(f, "no piece {i}"),
            Self::Version { offset, found } => write!(
                f,
                "a piece of format version {found} (at byte {offset}); this reader reads version {}",
                crate::VERSION
            ),
            Self::Series { offset, error } => {
                write!(f, "series chunk at byte {offset}: {error}")
            }
            Self::Overlap { offset, end } => {
                write!(
                    f,
                    "chunk at byte {offset} starts before item {end}, the end of the chunk before"
                )
            }
            Self::RelationOrder {
                offset,
                track_id,
                relation,
            } => write!(
                f,
                "chunk at byte {offset} of track {track_id}: monotone relation {relation:?} goes below the chunk \
                 before, with no break marked"
            ),
            Self::GridLayout { offset, track_id } => write!(
                f,
                "chunk at byte {offset} of track {track_id}: its grid's layout isn't the box's, or its definition \
                 doesn't read"
            ),
            Self::GridStart { offset, track_id } => write!(
                f,
                "series chunk at byte {offset} of track {track_id}: its grid start mark says otherwise than its grid"
            ),
        }
    }
}

impl<E: core::fmt::Debug> core::error::Error for ReadError<E> {}

/// Most bytes of blocks of definitions a reader reads looking for the layout of a piece's stretch after its newest
/// checkpoint: the layout's newest record behind that stretch.
pub const LAYOUT_READ_MAX: Bytes<u64> = Bytes::new(256 << 20);

/// How [TapeReader::open] looks for pieces.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OpenOptions {
    /// Most bytes looked through backwards from the end of an unclosed piece for its newest checkpoint before
    /// scanning what is left from its start instead.
    pub scan_back_max: Bytes<u64>,
    /// What the bytes are kept on. A file is read from its end (tails, checkpoints); a [Medium::Raw] is walked
    /// forward from [Self::start], since its end holds stale blocks or nothing and a stale tail there would pass
    /// for the newest piece.
    pub medium: Medium,
    /// Where a [Medium::Raw] walk starts: the medium's start, or a hint the medium layer gives (its own superblock).
    ///
    /// A start inside a run of blocks marked [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT) shows the run's tail, taken as a
    /// run: the blocks before the start are not read, so a group of puts there shows only its later items.
    pub start: u64,
    /// The gap rules of a [Medium::Raw] from its start, before the definitions say them; None: none until then.
    pub layout: Option<Layout>,
    /// Most bytes one state lookup spends, coded, decoded and held ([state::STATE_READ_MAX] by default).
    pub state_read_max: Bytes<u64>,
    /// Most state entries the reader keeps sorted over all its pieces ([state::STATE_CACHE_MAX] by default).
    pub state_cache_max: Count<Entry, u64>,
    /// Whether [TapeReader::read_block] and [TapeReader::range_hash] check the CRCs over payloads.
    pub check_payloads: PayloadCheck,
}

/// Whether a [TapeReader] checks the CRCs over the payloads of the blocks it reads for its caller
/// ([OpenOptions::check_payloads]).
///
/// The blocks that say where things are (index, close, tail, piece head) are checked whatever this says, and so is
/// every block's structure: an unchecked read differs only in the CRCs over a chunk's payload and a block's body.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PayloadCheck {
    /// Check unless the source is [trusted](ByteSource::trusted): a memory tape a writer of this process wrote is
    /// read unchecked, a file checked.
    #[default]
    BySource,
    /// Check every payload: a reader that looks for memory faults too.
    Always,
    /// Check no payload.
    Never,
}

impl PayloadCheck {
    /// Whether a reader of `src` checks payloads.
    pub fn checks<S: ByteSource + ?Sized>(self, src: &S) -> bool {
        match self {
            Self::BySource => !src.trusted(),
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// Most piece starts that index blocks found by their magic name, and that turn out not to be this tape's, a reader
/// checks before it scans the stretch instead ([TapeReader::open]).
pub const INDEX_STARTS_MAX: usize = 16;

/// Most blocks a reader reads whole looking for a block around a place: one that starts before it and runs past it.
pub const AROUND_CHECKS_MAX: u32 = 4;

/// Most bytes of final index heads a reader keeps of a closed piece once read.
///
/// A [TapeReader::track_pages], [TapeReader::series_stretches] or entry lookup after the first reads none of them
/// again. A piece whose heads take more has them read again by each lookup. Each head was read within its own caps:
/// this bounds only what stays.
const FINAL_HEAD_BYTES_KEPT_MAX: usize = 1 << 20;

/// Default of [OpenOptions::scan_back_max]: 256 MiB, room for a few checkpoint intervals of the largest chunks.
pub const DEFAULT_SCAN_BACK_MAX: Bytes<u64> = Bytes::new(256 << 20);

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            scan_back_max: DEFAULT_SCAN_BACK_MAX,
            medium: Medium::File,
            start: 0,
            layout: None,
            state_read_max: state::STATE_READ_MAX,
            state_cache_max: state::STATE_CACHE_MAX,
            check_payloads: PayloadCheck::BySource,
        }
    }
}

/// How a piece was found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// By its tail.
    Tail,
    /// By its newest checkpoint (or final) index block, `scanned` bytes after it read block by block.
    Checkpoint { scanned: u64 },
    /// Without an index: `scanned` bytes read block by block.
    Scan { scanned: u64 },
}

/// What [TapeReader::verify] checked of a piece, and what it left unchecked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verification {
    /// Whether every check held: each stretch against the hash its close states, the index against the blocks, the
    /// track rows, the append heads. Below [Integrity::Full] no hash is checked: the structure only.
    pub holds: bool,
    /// The piece's level: below [Integrity::Full], [Self::holds] claims no hash agreement.
    pub integrity: Integrity,
    /// The close record in force, where the check ends: its offset in the piece and the hash it states.
    pub close: (u64, ContentHash),
    /// The stretches checked, one per close record up to the one in force.
    pub stretches: usize,
    /// Where the bytes checked end in the byte source: the end of the tail of the close in force (its close record's
    /// start, when no tail ends it).
    pub checked_end: u64,
    /// The bytes after them that no close covers, their place in the source ([TapeReader::unclosed]); None when the
    /// close in force ends the piece's stretch.
    pub unchecked: Option<core::ops::Range<u64>>,
    /// The kind of the close's final index when this build doesn't read it ([Close::final_unknown]): the blocks are
    /// checked against the hashes and track rows, not against the index.
    pub final_unknown: Option<u8>,
}

/// A piece of the tape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceInfo {
    /// Where the piece starts in the byte source.
    pub start: u64,
    /// Where its good bytes end.
    pub end: u64,
    /// The piece's head as read, or its place left for the first read that needs it ([TapeReader::head]).
    head: HeadState,
    /// The piece's close in force and the row of each of its tracks, those of a short close ([Close::short]) gathered
    /// from the closes it rests on.
    pub close: Option<(Close, Vec<TrackRange>)>,
    /// The close is a short one and a close it rests on doesn't read: [Self::close] lacks rows. The blocks of the piece
    /// still read, and a writer going on after the close writes a full one.
    pub rows_lost: bool,
    /// The rows of a short close with the closes they go back to
    short_rows: Option<CloseRows>,
    /// The pieces of the chain the close names as removed on purpose, ascending by sequence number; empty without a
    /// close.
    pub removed: Vec<RemovedHole>,
    /// Why a good close record of the piece didn't read as its close: damage the block CRC missed, or rows this build
    /// doesn't read. The piece then has no end: its tail, if read, ends no chain ([TapeReader::summary]).
    pub close_error: Option<IndexError>,
    /// The close record's offset in the piece.
    pub close_offset: Option<u64>,
    /// The kind of an index block of the piece this build doesn't read ([IndexError::UnknownKind]): the final index's
    /// as the close names it ([Close::final_unknown]), else the newest such block a scan met. The reader skips it, and
    /// the piece's blocks come from its checkpoints or a scan.
    pub unknown_index: Option<u8>,
    pub tail: Option<Tail>,
    pub found: Found,
    /// Where the bytes stopped being good blocks, when a scan stopped before the end of the piece's stretch: a cut
    /// last block, damage, something that isn't a block, or a block of another session where no session may start
    /// (stale data behind the end of data).
    pub cut: Option<u64>,
    /// Stretches of the piece that no index block covers and no scan read, ascending: offset and length of each. A
    /// blank or bad stretch a scan read past, the session's data going on after it within the layout's
    /// [gap](Layout::gap_max); also, where an older index block is damaged, the bytes from the place the scan of the
    /// blocks before it stopped to the next block listed.
    pub gaps: Vec<(u64, u64)>,
    /// Blocks a scan took in place of the block before them: the same session and seq with other bytes (the later
    /// copy wins); their offsets. A copy with the same bytes is dropped silently.
    pub replaced: Vec<u64>,
    /// Runs of blocks marked [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT) a scan met without the block they belong with
    /// after them: offset and length of each. A crash inside a group of puts
    /// ([TapeWriter::put_group](crate::TapeWriter::put_group)) or a unit of chunks leaves one at the end of the
    /// piece; damage, a gap or a piece's end met inside a run leave one too. The scan lists none of their blocks in
    /// [TapeReader::entries], so a lookup takes a run whole or not at all.
    pub dropped_runs: Vec<(u64, u64)>,
    /// The format version of a piece of another one: its first block met is good and of that version, and the
    /// stretch from it to the end of the scan is read no further ([ReadError::Version] from every lookup).
    pub version: Option<u8>,
    /// Entries a scan or the checkpoint chain gave, in file order; None for a piece read by its tail
    entries: Option<Vec<IndexEntry>>,
    /// The walk where a scan was cut: the sessions and seqs a block past the cut must go on with
    cut_walk: Option<SessionState>,
    /// Where a walk goes on right after the newest checkpoint, for a piece found by its checkpoints
    after_checkpoint: Option<(u64, SessionState)>,
    /// Where the newest checkpoint starts in the byte source, for a piece found by its checkpoints
    checkpoint_start: Option<u64>,
    /// The last close a scan read with its tail, while a later close it met has none yet: in force unless that one's
    /// tail follows
    in_force: Option<InForce>,
    /// Where the close record a scan met last ends, in the piece: its tail starts there
    close_end: Option<u64>,
    /// The heads of the final index blocks, newest first, each at its offset: kept once read, up to
    /// [FINAL_HEAD_BYTES_KEPT_MAX]
    final_heads: Kept<Vec<FinalHead>>,
    /// The entries of a closed piece found without a final index block that doesn't read, once a lookup met it; None
    /// inside when each index block reads
    recovered: Kept<Option<index_loss::Recovered>>,
    /// The entries with those of a levels track an older writer listed under no track named again; None within: none
    /// is so.
    relisted: Kept<Option<Vec<IndexEntry>>>,
    /// The stretches its writer couldn't read and its index doesn't list, once a lookup looked for them
    unlisted: Kept<Vec<(u64, u64)>>,
}

/// A close record of a piece with its rows, offset and tail.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InForce {
    close: (Close, Vec<TrackRange>),
    removed: Vec<RemovedHole>,
    offset: Option<u64>,
    tail: Tail,
}

/// How the block at a piece's start read as its head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadRead {
    /// The head and its track starts; None where the piece starts with no good piece head block.
    pub head: Option<(PieceHead, Vec<TrackStart>)>,
    /// The numbers of the tracks that ended for good before the piece and have no row any more: such a track had
    /// records, in pieces that were gone when its row went. A number in no row and not here had none before the piece.
    pub ended: EndedNumbers,
    /// Why a good piece head block at the piece's start didn't read as its head: damage, or an integrity level this
    /// build doesn't know ([IndexError::UnknownIntegrity]), for which every lookup in the piece returns it
    /// ([ReadError::Index]).
    pub error: Option<IndexError>,
    /// The links of a head of an integrity level this build refuses.
    refused_link: Option<HeadLink>,
}

impl HeadRead {
    /// The good piece head block `block` as a piece's head, or why it doesn't read as one.
    fn of(block: &Block<'_>) -> Self {
        match PieceHeadBlock::read(block) {
            Ok(h) => Self {
                head: Some((h.head(), h.tracks().collect())),
                ended: h.ended_numbers(),
                error: None,
                refused_link: None,
            },
            Err(e) => Self {
                head: None,
                ended: EndedNumbers::new(),
                error: Some(e),
                refused_link: PieceHeadBlock::refused(block).map(|(link, _)| link),
            },
        }
    }

    /// The error the piece is refused with: its head is of an integrity level this build doesn't handle.
    fn refused(&self) -> Option<IndexError> {
        self.refused_link.and(self.error)
    }

    /// The piece's integrity level, as its head names it: [Integrity::Full] for a piece without a head.
    pub fn integrity(&self) -> Integrity {
        self.head
            .as_ref()
            .map_or(Integrity::Full, |(h, _)| h.integrity)
    }
}

/// A piece's head: read at the open, or left at its place for the first read that needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HeadState {
    Read(HeadRead),
    Deferred(DeferredHead),
}

/// The place of a piece head block an open didn't read: the piece's start, and the length its header states.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeferredHead {
    at: u64,
    len: usize,
    /// The head once read.
    read: Kept<HeadRead>,
}

/// A value set once on first need, shared by the reader's lookups.
#[cfg(feature = "std")]
type Once<T> = std::sync::OnceLock<T>;
#[cfg(not(feature = "std"))]
type Once<T> = core::cell::OnceCell<T>;

/// The head of a final index block, at its offset in the piece.
type FinalHead = (u64, Vec<u8>);

/// What a reader read of a piece once and keeps for the lookups after: equal whatever it holds, since it holds only
/// what a read of the same bytes gives again.
#[derive(Clone, Default)]
struct Kept<T>(Once<T>);

impl<T> PartialEq for Kept<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Kept<T> {}

impl<T> core::fmt::Debug for Kept<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Kept")
    }
}

impl PieceInfo {
    /// Where a walk of the piece's bytes goes on right after its newest checkpoint: the offset in the byte source
    /// right after the checkpoint block, with the gap rules the piece's definitions state. A follower that starts
    /// there ([FileBlocks::resume](crate::FileBlocks::resume)) reads the blocks the checkpoint doesn't list, as this
    /// reader scanned them. None for a piece not found by a checkpoint.
    #[cfg(feature = "std")]
    pub fn after_checkpoint(&self) -> Option<crate::WalkPoint> {
        self.after_checkpoint
            .map(|(offset, walk)| crate::WalkPoint::new(offset, walk))
    }

    /// The bytes of the byte source the piece's newest checkpoint block takes; they end where [Self::after_checkpoint]
    /// goes on. None for a piece not found by a checkpoint.
    pub fn newest_checkpoint(&self) -> Option<core::ops::Range<u64>> {
        let (end, _) = self.after_checkpoint?;
        Some(self.checkpoint_start?..end)
    }

    /// The gaps of the stretch a scan read last: not those among the blocks its checkpoints list.
    pub(crate) fn gaps_scanned(&self) -> impl Iterator<Item = (u64, u64)> {
        let from = self.after_checkpoint.map_or(0, |(offset, _)| offset);
        self.gaps.iter().copied().filter(move |(at, _)| *at >= from)
    }

    /// The piece as found, without the index entries its scan or checkpoints gave, which are not copied: what a
    /// caller keeps that holds the entries elsewhere or needs none. A scanned piece's entries are most of what it holds.
    /// What was found without a damaged final index stays ([Self::index_loss]): it is not found twice.
    pub fn without_entries(&self) -> Self {
        let Self {
            start,
            end,
            head,
            close,
            rows_lost,
            short_rows,
            removed,
            close_error,
            close_offset,
            unknown_index,
            tail,
            found,
            cut,
            gaps,
            replaced,
            dropped_runs,
            version,
            entries: _,
            cut_walk,
            after_checkpoint,
            checkpoint_start,
            in_force,
            close_end,
            final_heads: _,
            recovered,
            relisted,
            unlisted,
        } = self;
        Self {
            start: *start,
            end: *end,
            head: head.clone(),
            close: close.clone(),
            rows_lost: *rows_lost,
            short_rows: short_rows.clone(),
            removed: removed.clone(),
            close_error: *close_error,
            close_offset: *close_offset,
            unknown_index: *unknown_index,
            tail: *tail,
            found: *found,
            cut: *cut,
            gaps: gaps.clone(),
            replaced: replaced.clone(),
            dropped_runs: dropped_runs.clone(),
            version: *version,
            entries: None,
            cut_walk: *cut_walk,
            after_checkpoint: *after_checkpoint,
            checkpoint_start: *checkpoint_start,
            in_force: in_force.clone(),
            close_end: *close_end,
            final_heads: Kept::default(),
            recovered: recovered.clone(),
            relisted: relisted.clone(),
            unlisted: unlisted.clone(),
        }
    }

    /// The piece's head as read so far: None for one an open left for the first read that needs it
    /// ([TapeReader::head] reads it).
    pub fn head_read(&self) -> Option<&HeadRead> {
        match &self.head {
            HeadState::Read(h) => Some(h),
            HeadState::Deferred(d) => d.read.0.get(),
        }
    }

    /// The piece's head, read with `read` (`n` bytes at an offset in the source) and kept where the open left it.
    fn head_with<E>(
        &self,
        read: impl FnOnce(u64, usize) -> Result<Vec<u8>, ReadError<E>>,
    ) -> Result<&HeadRead, ReadError<E>> {
        let d = match &self.head {
            HeadState::Read(h) => return Ok(h),
            HeadState::Deferred(d) => d,
        };
        if let Some(h) = d.read.0.get() {
            return Ok(h);
        }
        let h = match OwnedBlock::read(read(d.at, d.len)?) {
            Ok(b) if b.block().kind == BlockKind::PieceHead => HeadRead::of(&b.block()),
            _ => HeadRead::default(),
        };
        Ok(d.read.0.get_or_init(|| h))
    }

    fn new(start: u64, found: Found) -> Self {
        Self {
            start,
            end: start,
            head: HeadState::Read(HeadRead::default()),
            close: None,
            rows_lost: false,
            short_rows: None,
            removed: Vec::new(),
            close_error: None,
            close_offset: None,
            unknown_index: None,
            tail: None,
            found,
            cut: None,
            gaps: Vec::new(),
            replaced: Vec::new(),
            dropped_runs: Vec::new(),
            version: None,
            entries: Some(Vec::new()),
            cut_walk: None,
            after_checkpoint: None,
            checkpoint_start: None,
            in_force: None,
            close_end: None,
            final_heads: Kept::default(),
            recovered: Kept::default(),
            relisted: Kept::default(),
            unlisted: Kept::default(),
        }
    }

    /// The rows of a short close with the closes they go back to; None for a full one, or when they are lost.
    pub(crate) fn short_rows(&self) -> Option<&CloseRows> {
        self.short_rows.as_ref()
    }

    /// Take the good close record `block` at `offset` in the piece, met by a scan: the piece's close from here on.
    /// The close before it, read with its tail, stays in force until this one's tail is read.
    fn meet_close(&mut self, block: &Block<'_>, offset: Option<u64>) {
        self.close_end = offset.and_then(|at| at.checked_add(wide(block.len())));
        if let (Some(close), Some(tail), None) =
            (self.close.take(), self.tail.take(), &self.close_error)
        {
            self.in_force = Some(InForce {
                close,
                removed: core::mem::take(&mut self.removed),
                offset: self.close_offset,
                tail,
            });
        }
        match CloseBlock::read(block) {
            Ok(f) => {
                self.close = Some((f.close(), f.tracks().collect()));
                self.removed = f.removed().collect();
                self.close_error = None;
                self.close_offset = offset;
            }
            Err(e) => self.close_error = Some(e),
        }
    }

    /// Whether `tail`, a tail block at `tail_at` in the piece, ends the piece's close: it follows the close record
    /// right away and names it ([Tail::ends]).
    fn ends_close(&self, tail: &Tail, tail_at: Option<u64>) -> bool {
        let (Some((close, _)), Some(at)) = (&self.close, self.close_offset) else {
            return false;
        };
        self.close_error.is_none()
            && self.close_end.is_some()
            && self.close_end == tail_at
            && tail.ends(close, at)
    }

    /// End a scan of the piece: a close met without its tail after it (a crash in the end of an append) leaves the
    /// close before it in force.
    fn settle_close(&mut self) {
        let Some(f) = self.in_force.take() else {
            return;
        };
        if self.tail.is_none() || self.close_error.is_some() {
            self.close = Some(f.close);
            self.removed = f.removed;
            self.close_offset = f.offset;
            self.tail = Some(f.tail);
            self.close_error = None;
        }
    }

    /// Take the good piece head block `block` as the piece's head, or keep why it doesn't read as one.
    fn take_head(&mut self, block: &Block<'_>) {
        self.head = HeadState::Read(HeadRead::of(block));
    }

    /// Whether the piece ends at its last close record: a good close and its tail, no good block after the tail. A
    /// piece with a close and blocks after its tail was written on after it, the writer still writing or stopped by
    /// a crash: closed up to [Self::closed_end], its unclosed tail read as an unclosed piece is. Bytes after the tail
    /// that read as no block (an append torn in its append head) leave the piece closed, [Self::cut] at them.
    pub fn is_closed(&self) -> bool {
        self.closed_end() == Some(self.end)
    }

    /// Where the piece's last good close ends in the byte source: the end of its tail; None without one.
    pub fn closed_end(&self) -> Option<u64> {
        let (close, _) = self.close.as_ref().filter(|_| self.close_error.is_none())?;
        let tail = self
            .tail
            .filter(|t| self.close_offset.is_some_and(|at| t.ends(close, at)))?;
        self.start.checked_add(tail.piece_len)
    }

    /// Whether a lookup reads the piece, whose head read as `head`: one of this reader's version
    /// ([ReadError::Version] else) and an integrity level it handles ([HeadRead::error] else).
    fn readable<E>(&self, head: &HeadRead) -> Result<(), ReadError<E>> {
        self.of_this_version()?;
        match head.refused() {
            Some(e) => Err(ReadError::Index(e)),
            None => Ok(()),
        }
    }

    /// [ReadError::Version] for a piece of another format version.
    fn of_this_version<E>(&self) -> Result<(), ReadError<E>> {
        match self.version {
            Some(found) => Err(ReadError::Version {
                offset: self.start,
                found,
            }),
            None => Ok(()),
        }
    }

    /// What [check_chain] needs of the piece, whose head read as `head`: from its head, or from its close when the
    /// head is lost; None for one without either. Its end is the close's, or the tail's when no close record was
    /// refused ([Self::close_error]): a refused close leaves the piece open.
    fn summary_of(&self, head: &HeadRead) -> Option<PieceSummary> {
        let tail = self.tail.filter(|_| self.close_error.is_none());
        let end = self
            .close
            .as_ref()
            .map(|(f, _)| (f.reason, f.hash, f.next))
            .or(tail.map(|t| (t.reason, t.hash, t.next)));
        let unclosed = end.is_some() && !self.is_closed();
        if let Some((h, _)) = &head.head {
            return Some(PieceSummary {
                ident: h.ident,
                prev: h.prev,
                end,
                unclosed,
                head: HeadStatus::Read,
                removed: self.removed.clone(),
                integrity: Some(h.integrity),
            });
        }
        if let Some((link, error)) = head.refused_link.zip(head.error) {
            return Some(PieceSummary {
                ident: link.ident,
                prev: link.prev,
                end,
                unclosed,
                head: HeadStatus::Refused(error),
                removed: self.removed.clone(),
                integrity: None,
            });
        }
        // a head lost to damage: the close of a piece that had one carries its ident
        let ident = self.close.as_ref().and_then(|(f, _)| f.ident)?;
        Some(PieceSummary {
            ident,
            prev: None,
            end,
            unclosed,
            head: HeadStatus::Lost,
            removed: self.removed.clone(),
            integrity: None,
        })
    }
}

/// `n` as a `u64`.
pub(crate) fn wide(n: usize) -> u64 {
    const { assert!(usize::BITS <= u64::BITS, "a usize fits a u64") };
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `n` as the `u32` of [BlockError::BadLength]; `u32::MAX` for a longer one, over any block's length either way.
pub(crate) fn report_len(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A block checked once, its bytes owned: lent out as a [Block] again without a second check.
#[derive(Clone, Debug)]
pub(crate) struct OwnedBlock {
    bytes: Vec<u8>,
    /// The header of the block `bytes` holds whole
    head: Block<'static>,
}

impl OwnedBlock {
    /// Check `bytes` as one whole block.
    pub(crate) fn read(bytes: Vec<u8>) -> Result<Self, BlockError> {
        let b = Block::read(&bytes)?;
        if b.len() != bytes.len() {
            return Err(BlockError::BadLength(report_len(bytes.len())));
        }
        let head = b.detach();
        Ok(Self { bytes, head })
    }

    #[expect(
        clippy::expect_used,
        reason = "OwnedBlock::read checked these bytes as one whole block, at least HEADER_LEN + CRC_LEN long"
    )]
    pub(crate) fn block(&self) -> Block<'_> {
        self.head
            .on(&self.bytes)
            .expect("OwnedBlock::read checked these bytes as one whole block")
    }

    #[cfg(feature = "std")]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(feature = "std")]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Longest read a [TapeReader] makes at once: a block's length. A longer length the bytes state is damage.
const READ_LEN_MAX: usize = MAX_BLOCK_LEN;

/// Bytes [TapeReader::newest_index] and the blank checks read at once.
const WINDOW: usize = 64 * 1024;

/// A tape read by positional reads, see the [module docs](self).
pub struct TapeReader<S> {
    src: S,
    len: u64,
    /// [ByteSource::start]: no piece is looked for before it
    front: u64,
    /// [OpenOptions::check_payloads] as it applies to the source
    check_payloads: bool,
    pieces: Vec<PieceInfo>,
    /// [OpenOptions::medium]
    medium: Medium,
    /// [OpenOptions::state_read_max]
    state_read_max: u64,
    /// The pieces' state entries sorted, shared by the reader's lookups
    states: state::StateCache,
}

type R<T, S> = Result<T, ReadError<<S as ByteSource>::Error>>;

/// A close record and its rows, its offset in the piece and its tail, read whole.
type WholeClose = (((Close, Vec<TrackRange>), Vec<RemovedHole>), u64, Tail);

/// A series timeline and the chunks left out of it, each with its error.
type Timeline<S> = (SeriesTimeline, Vec<ReadError<<S as ByteSource>::Error>>);

impl<S: ByteSource> TapeReader<S> {
    /// Find the pieces of `src` with the default [OpenOptions].
    pub fn open(src: S) -> R<Self, S> {
        Self::open_with(src, OpenOptions::default())
    }

    /// A reader of `src` that knows none of its pieces: what reads a piece found before.
    fn over(src: S) -> R<Self, S> {
        let options = OpenOptions::default();
        let len = src.size().map_err(ReadError::Source)?;
        let front = src.start().map_err(ReadError::Source)?.min(len);
        let check_payloads = options.check_payloads.checks(&src);
        Ok(Self {
            src,
            len,
            front,
            check_payloads,
            pieces: Vec::new(),
            medium: options.medium,
            state_read_max: options.state_read_max.get(),
            states: state::StateCache::new(crate::cap_usize(options.state_cache_max.get())),
        })
    }

    /// Find the pieces of `src` as `options` say.
    ///
    /// # Panics
    ///
    /// When [OpenOptions::layout] is not [valid](Layout::is_valid).
    pub fn open_with(src: S, options: OpenOptions) -> R<Self, S> {
        let mut r = Self::find_pieces(src, options)?;
        let mut pieces = core::mem::take(&mut r.pieces);
        for p in &mut pieces {
            r.gather_rows(p)?;
        }
        r.pieces = pieces;
        Ok(r)
    }

    /// [Self::open_with], the rows of a short close as its record holds them.
    fn find_pieces(src: S, options: OpenOptions) -> R<Self, S> {
        let mut r = Self::over(src)?;
        let (len, front) = (r.len, r.front);
        r.check_payloads = options.check_payloads.checks(&r.src);
        r.medium = options.medium;
        r.state_read_max = options.state_read_max.get();
        r.states = state::StateCache::new(crate::cap_usize(options.state_cache_max.get()));
        if options.medium == Medium::Raw {
            let mut walk = SessionState::new(Medium::Raw);
            if let Some(l) = &options.layout {
                walk.set_layout(l);
            }
            let start = options.start.clamp(front, len);
            r.pieces = r.scan_with(
                start,
                len,
                PieceInfo::new(start, Found::Scan { scanned: 0 }),
                walk,
                After::End,
            )?;
            return Ok(r);
        }
        let mut hi = len;
        let mut rev: Vec<PieceInfo> = Vec::new();
        // closed pieces a recovery found by their tails on the way to a start of this tape's, oldest first
        let mut known: Vec<PieceInfo> = Vec::new();
        while hi > front {
            let tailed = match known.last() {
                Some(p) if p.end == hi => known.pop(),
                _ => r.by_tail(hi)?,
            };
            if let Some(p) = tailed
                && p.start < hi
            {
                hi = p.start;
                rev.push(p);
                continue;
            }
            let (closed, mut found) = r.recover(hi, options)?;
            known = closed;
            // the recovery reached back into closed pieces (an unclosed piece without a checkpoint of its own
            // found the one before by its final index): those are found by their tails, the rest is unclosed
            if let Some(k) = found.iter().rposition(|p| p.tail.is_some())
                && let Some(closed) = found.get(k)
                && found
                    .get(k.saturating_add(1))
                    .is_some_and(|n| closed.end <= n.start)
                && closed.end < hi
            {
                hi = closed.end;
                rev.extend(found.drain(k.saturating_add(1)..).rev());
                continue;
            }
            let Some(first) = found.first().filter(|f| f.start < hi) else {
                break;
            };
            hi = first.start;
            rev.extend(found.into_iter().rev());
        }
        rev.reverse();
        r.pieces = rev;
        Ok(r)
    }

    /// Take piece `i` by its blocks from its start, as a piece no tail ends: for a closed piece whose final index
    /// doesn't read ([Self::entries]), as a power failure leaves one that lost a page of its last append
    /// ([CloseSync::LeftToOs](crate::CloseSync::LeftToOs)).
    ///
    /// The piece then ends at the first bytes that are no block of it ([PieceInfo::cut]), its close is the last one
    /// whole before them, and its entries are those of the blocks up to there. A piece not found by its tail, or of
    /// another version, stays as it is.
    pub fn walk_piece(&mut self, i: usize) -> R<(), S> {
        let p = self.pieces.get(i).ok_or(ReadError::NoPiece(i))?;
        if p.found != Found::Tail || p.version.is_some() {
            return Ok(());
        }
        let start = p.start;
        let found = self.scan(
            start,
            p.end,
            PieceInfo::new(start, Found::Scan { scanned: 0 }),
        )?;
        let Some(mut walked) = found.into_iter().next() else {
            return Ok(());
        };
        self.gather_rows(&mut walked)?;
        if let Some(p) = self.pieces.get_mut(i) {
            *p = walked;
        }
        Ok(())
    }

    /// Gather the rows of `p`'s short close from the closes it rests on ([crate::piece::rows]): each is read once, at
    /// most 15 for each hexadecimal digit of its number.
    fn gather_rows(&self, p: &mut PieceInfo) -> R<(), S> {
        let (Some((close, rows)), Some(at)) = (&mut p.close, p.close_offset) else {
            return Ok(());
        };
        let Some(short) = close.short else {
            return Ok(());
        };
        let mut found = Gathered::from(at, short, rows);
        // each close lies before the one resting on it
        while let Some(off) = found.next() {
            let Some(abs) = p.start.checked_add(off) else {
                break;
            };
            let Ok((b, _)) = self.good_block(abs, p.end)? else {
                break;
            };
            let Ok(c) = CloseBlock::read(&b.block()) else {
                break;
            };
            if c.close().ident != close.ident || !found.take(&c.close(), c.tracks()) {
                break;
            }
        }
        p.short_rows = found.whole();
        match &p.short_rows {
            Some(whole) => *rows = whole.rows().collect(),
            None => p.rows_lost = true,
        }
        Ok(())
    }

    /// Length of the byte source.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The pieces, in file order.
    pub fn pieces(&self) -> &[PieceInfo] {
        &self.pieces
    }

    /// Where a walk of the byte source goes on right after the close of piece `i`: the end of its tail, where the
    /// next piece starts, with the gap rules the piece's definitions state at its end, as a walk from the first block
    /// holds them there. A follower that starts there ([FileBlocks::resume](crate::FileBlocks::resume)) reads the
    /// next piece from its head. None for a piece found without its tail, or whose layout at its end doesn't read.
    #[cfg(feature = "std")]
    pub fn after_close(&self, i: usize) -> R<Option<crate::WalkPoint>, S> {
        let piece = self.piece(i)?;
        let Some(end) = piece
            .tail
            .as_ref()
            .and_then(|t| piece.start.checked_add(t.piece_len))
        else {
            return Ok(None);
        };
        let at = self.definitions_of(i, u64::MAX, |s| *s == crate::state::Slot::Layout)?;
        if !at.lost.is_empty() || !at.uncovered.is_empty() || at.spent {
            return Ok(None);
        }
        let mut walk = SessionState::new(Medium::File);
        if let Some(s) = at.items.get(&crate::state::Slot::Layout) {
            match <crate::Describe<'_> as shrink_wrap::DeserializeShrinkWrap>::from_ww_bytes(
                &s.item,
            ) {
                Ok(crate::Describe::Layout(l)) if l.is_valid() => walk.set_layout(&l),
                _ => return Ok(None),
            }
        }
        Ok(Some(crate::WalkPoint::new(end, walk)))
    }

    pub fn source(&self) -> &S {
        &self.src
    }

    /// How the pieces with a head link up ([Self::summary]); its indices are into [Self::pieces]. Reads each head an
    /// open left for later. A piece of another format version is [ReadError::Version]: its head doesn't read.
    pub fn chain(&self) -> R<ChainReport, S> {
        let mut at = Vec::new();
        let mut s = Vec::new();
        for (i, p) in self.pieces.iter().enumerate() {
            if let Some(summary) = p.summary_of(self.head_of(p)?) {
                at.push(i);
                s.push(summary);
            }
        }
        let mut r = check_chain(&s);
        for k in r
            .order
            .iter_mut()
            .chain(&mut r.strays)
            .chain(&mut r.refused)
            .chain(&mut r.unproven)
        {
            // check_chain's indices are into the summaries, one per piece in `at`
            if let Some(i) = at.get(*k) {
                *k = *i;
            }
        }
        Ok(r)
    }

    /// How the block at piece `i`'s start read as its head. A closed piece found by its tail whose close names its
    /// ident has its head read here, on first need, and kept; [Self::chain], [Self::summary], [Self::verify] and every
    /// lookup in the piece read it so. A piece of another format version is [ReadError::Version].
    pub fn head(&self, i: usize) -> R<&HeadRead, S> {
        self.head_of(self.pieces.get(i).ok_or(ReadError::NoPiece(i))?)
    }

    /// What [check_chain] needs of piece `i`: from its head, or from its close when the head is lost; None for one
    /// without either. Its end is the close's, or the tail's when no close record was refused
    /// ([PieceInfo::close_error]): a refused close leaves the piece open.
    pub fn summary(&self, i: usize) -> R<Option<PieceSummary>, S> {
        let p = self.pieces.get(i).ok_or(ReadError::NoPiece(i))?;
        Ok(p.summary_of(self.head_of(p)?))
    }

    /// How the block at piece `p`'s start read as its head: read now and kept, where the open left it. A piece of
    /// another format version is [ReadError::Version]: its head would read with this version's layout.
    fn head_of<'p>(&self, p: &'p PieceInfo) -> R<&'p HeadRead, S> {
        p.of_this_version()?;
        p.head_with(|at, n| self.read(at, n))
    }

    /// Piece `i`, one of this reader's version and an integrity level it handles.
    fn piece(&self, i: usize) -> R<&PieceInfo, S> {
        let p = self.pieces.get(i).ok_or(ReadError::NoPiece(i))?;
        p.readable(self.head_of(p)?)?;
        Ok(p)
    }

    /// `n` bytes at `offset`: at most [READ_LEN_MAX], within the source.
    fn read(&self, offset: u64, n: usize) -> R<Vec<u8>, S> {
        let within = offset
            .checked_add(wide(n))
            .is_some_and(|end| end <= self.len);
        if n > READ_LEN_MAX || !within {
            return Err(ReadError::Block {
                offset,
                error: BlockError::Short { needed: n },
            });
        }
        let mut buf = vec![0u8; n];
        self.src
            .read_at(offset, &mut buf)
            .map_err(ReadError::Source)?;
        Ok(buf)
    }

    /// The whole block at `offset`, if one is there within `hi` and at most `max` long, and where it ends; not
    /// checked yet.
    fn block_bytes(
        &self,
        offset: u64,
        hi: u64,
        max: usize,
    ) -> R<Result<(Vec<u8>, u64), BlockError>, S> {
        if hi.saturating_sub(offset) < wide(HEADER_LEN) {
            return Ok(Err(BlockError::Short { needed: HEADER_LEN }));
        }
        let header = self.read(offset, HEADER_LEN)?;
        let len = match block_len(&header) {
            Ok(l) if l <= max => l,
            Ok(l) => return Ok(Err(BlockError::BadLength(report_len(l)))),
            Err(e) => return Ok(Err(e)),
        };
        let Some(end) = offset.checked_add(wide(len)).filter(|end| *end <= hi) else {
            return Ok(Err(BlockError::Short { needed: len }));
        };
        Ok(Ok((self.read(offset, len)?, end)))
    }

    /// A good block at `offset` within `hi` and where it ends, or why not.
    fn good_block(&self, offset: u64, hi: u64) -> R<Result<(OwnedBlock, u64), BlockError>, S> {
        Ok(match self.block_bytes(offset, hi, MAX_BLOCK_LEN)? {
            Ok((bytes, end)) => OwnedBlock::read(bytes).map(|b| (b, end)),
            Err(e) => Err(e),
        })
    }

    /// The closed piece whose tail ends at `hi`, when its tail and close are good.
    fn by_tail(&self, hi: u64) -> R<Option<PieceInfo>, S> {
        let Some(tail_at) = hi.checked_sub(wide(TAIL_LEN)) else {
            return Ok(None);
        };
        let tb = self.read(tail_at, TAIL_LEN)?;
        let Ok(tail) = Tail::read(&tb) else {
            return Ok(None);
        };
        let Some(start) = hi.checked_sub(tail.piece_len) else {
            return Ok(None);
        };
        let Some(close_at) = start.checked_add(tail.close_offset) else {
            return Ok(None);
        };
        // the close record the tail names ends where the tail starts: nothing lies between them, so the tail's length
        // of it is read at once
        let Some(close_len) = usize::try_from(tail.close_len)
            .ok()
            .filter(|n| *n <= READ_LEN_MAX && close_at.checked_add(wide(*n)) == Some(tail_at))
        else {
            return Ok(None);
        };
        let Ok(fb) = OwnedBlock::read(self.read(close_at, close_len)?) else {
            return Ok(None);
        };
        let Ok(fin) = CloseBlock::read(&fb.block()) else {
            return Ok(None);
        };
        let close = fin.close();
        if !tail.ends(&close, tail.close_offset) {
            return Ok(None);
        }
        let mut p = PieceInfo::new(start, Found::Tail);
        p.end = hi;
        // a piece starts with its head, or with blocks of data when its head is lost: never written on after a close.
        // The first block's header says which: only a good append head there is read whole. A piece head is read
        // when first needed where the close names the piece's ident, which a chain needs of a piece first.
        match self.first_block(start, hi)? {
            Some((BlockKind::AppendHead, len)) => {
                if self.whole_block(start, len)?.is_some() {
                    return Ok(None);
                }
            }
            Some((BlockKind::PieceHead, len)) if close.ident.is_some() => {
                p.head = HeadState::Deferred(DeferredHead {
                    at: start,
                    len,
                    read: Kept::default(),
                });
            }
            Some((BlockKind::PieceHead, len)) => self.take_head_at(start, len, &mut p)?,
            _ => {}
        }
        p.close = Some((close, fin.tracks().collect()));
        p.removed = fin.removed().collect();
        p.close_offset = Some(tail.close_offset);
        p.tail = Some(tail);
        p.entries = None;
        self.take_unknown_final(&mut p, close_at)?;
        Ok(Some(p))
    }

    /// Take the good block at `offset` within `hi`, if it is one, as `p`'s head.
    fn head_at(&self, offset: u64, hi: u64, p: &mut PieceInfo) -> R<(), S> {
        if let Some((BlockKind::PieceHead, len)) = self.first_block(offset, hi)? {
            self.take_head_at(offset, len, p)?;
        }
        Ok(())
    }

    /// Take the good block of `len` bytes at `offset`, if it is one, as `p`'s head.
    fn take_head_at(&self, offset: u64, len: usize, p: &mut PieceInfo) -> R<(), S> {
        if let Some(b) = self.whole_block(offset, len)? {
            p.take_head(&b.block());
        }
        Ok(())
    }

    /// The kind and length the header at `offset` states, when it reads as a block's within `hi`; its bytes after the
    /// header unread.
    fn first_block(&self, offset: u64, hi: u64) -> R<Option<(BlockKind, usize)>, S> {
        if hi.saturating_sub(offset) < wide(HEADER_LEN) {
            return Ok(None);
        }
        let header = self.read(offset, HEADER_LEN)?;
        let (Some(h), Ok(len)) = (crate::header::Header::of(&header), block_len(&header)) else {
            return Ok(None);
        };
        let within = offset.checked_add(wide(len)).is_some_and(|end| end <= hi);
        Ok(within.then(|| (BlockKind::from_u8(h.kind), len)))
    }

    /// The block of `len` bytes at `offset`, when it is good and exactly that long.
    fn whole_block(&self, offset: u64, len: usize) -> R<Option<OwnedBlock>, S> {
        Ok(OwnedBlock::read(self.read(offset, len)?).ok())
    }

    /// The pieces of the unclosed stretch ending at `hi`: from the newest index block in reach that is a block of this
    /// tape ([Self::own_start]), else scanned from the start. Also the closed pieces found by their tails before
    /// them, oldest first, on the way to a start of this tape's.
    ///
    /// An index block found by its magic may be bytes of an item (a tape carried whole in a block of this one): its
    /// piece start must be one of this tape's. At most [INDEX_STARTS_MAX] starts that aren't are checked.
    fn recover(&self, hi: u64, options: OpenOptions) -> R<(Vec<PieceInfo>, Vec<PieceInfo>), S> {
        let lo = hi
            .saturating_sub(options.scan_back_max.get())
            .max(self.front);
        let mut below = hi;
        let mut foreign: Vec<u64> = Vec::new();
        while let Some((at, ob, end)) = self.newest_index(hi, lo, below)? {
            below = at;
            let block = ob.block();
            let Ok(ix) = IndexBlock::read(&block) else {
                continue;
            };
            // a piece that started before the front is scanned from it
            let Some(start) = at
                .checked_sub(ix.self_offset())
                .filter(|s| *s >= self.front)
            else {
                break;
            };
            if foreign.contains(&start) {
                continue;
            }
            if let Some(closed) = self.own_start(start)? {
                return Ok((
                    closed,
                    self.by_checkpoint(hi, start, at, end, &ix, After::End)?,
                ));
            }
            if foreign.len() >= INDEX_STARTS_MAX {
                break;
            }
            foreign.push(start);
        }
        Ok((Vec::new(), self.scan_all(hi)?))
    }

    /// Whether `start`, the start of a piece as an index block's offset says, is a start of this tape's: the front, the
    /// end of a closed piece found by its tail whose start is one in turn, or a place no good block runs across (a
    /// piece appended after junk, a torn piece or damage). Gives the closed pieces found on the way, oldest first.
    ///
    /// A start inside a good block is not one: the bytes of an item there (a tape carried whole) hold a piece head,
    /// index blocks and tails of their own. A start inside a block that isn't good is: its bytes may be a torn write
    /// and a piece after it, which nothing tells from an item.
    fn own_start(&self, start: u64) -> R<Option<Vec<PieceInfo>>, S> {
        let mut closed = Vec::new();
        let mut s = start;
        while s > self.front {
            match self.by_tail(s)? {
                Some(p) if p.start < s => {
                    s = p.start;
                    closed.push(p);
                }
                _ => break,
            }
        }
        if s > self.front && self.around(s)? {
            return Ok(None);
        }
        closed.reverse();
        Ok(Some(closed))
    }

    /// Whether a good block that starts before `x` runs past it: `x` lies inside it. Looked for backwards [WINDOW]
    /// bytes at a time, as far as a block reaches ([MAX_BLOCK_LEN]). At most [AROUND_CHECKS_MAX] blocks whose header
    /// says they run past `x` are read whole; past that `x` counts as inside one, so the stretch is scanned instead.
    fn around(&self, x: u64) -> R<bool, S> {
        // a header starting just before a window's end reaches into the next window's bytes
        const HEADER_REST: usize = HEADER_LEN - 1;
        let lo = x
            .saturating_sub(wide(MAX_BLOCK_LEN))
            .saturating_add(1)
            .max(self.front);
        let mut checks = 0;
        let mut end = x;
        while end > lo {
            let from = end.saturating_sub(wide(WINDOW)).max(lo);
            let to = end.saturating_add(wide(HEADER_REST)).min(self.len);
            let win = self.read(
                from,
                read_len(to.saturating_sub(from), WINDOW + HEADER_REST),
            )?;
            let starts = read_len(end.saturating_sub(from), WINDOW);
            for i in (0..starts).rev() {
                let Some(header) = win.get(i..).filter(|w| w.starts_with(&MAGIC)) else {
                    continue;
                };
                let Ok(len) = block_len(header) else {
                    continue;
                };
                let Some(at) = from.checked_add(wide(i)) else {
                    continue;
                };
                if at.saturating_add(wide(len)) <= x {
                    continue;
                }
                if checks == AROUND_CHECKS_MAX {
                    return Ok(true);
                }
                checks = checks.saturating_add(1);
                if self.good_block(at, self.len)?.is_ok() {
                    return Ok(true);
                }
            }
            end = from;
        }
        Ok(false)
    }

    /// Every piece from [Self::front] to `hi`, found by a scan.
    fn scan_all(&self, hi: u64) -> R<Vec<PieceInfo>, S> {
        self.scan(
            self.front,
            hi,
            PieceInfo::new(self.front, Found::Scan { scanned: 0 }),
        )
    }

    /// The piece at `start` whose newest checkpoint `ix` is at `at` (ending at `end`), the stretch after it to `hi`
    /// scanned; `after` says what follows `hi`.
    fn by_checkpoint(
        &self,
        hi: u64,
        start: u64,
        at: u64,
        end: u64,
        ix: &IndexBlock<'_>,
        after: After,
    ) -> R<Vec<PieceInfo>, S> {
        let mut piece = PieceInfo::new(start, Found::Checkpoint { scanned: 0 });
        self.head_at(start, hi, &mut piece)?;
        let mut lists = vec![ix.entries().collect::<Vec<_>>()];
        let mut prev = ix.prev();
        // offset in the piece and in the source of the oldest good checkpoint
        let (mut newest, mut newest_at) = (ix.self_offset(), at);
        let mut chain_whole = true;
        // the kind of the chain so far: checkpoints written on after a close go back into that close's final index
        let mut kind = ix.kind();
        let mut sorted = kind == IndexKind::Final;
        // the newest final index block followed by a whole close: its offset in the piece, that close and its tail
        let mut final_met = if ix.kind() == IndexKind::Final {
            self.close_after(start, ix.self_offset(), end, hi)?
                .map(|c| (ix.self_offset(), c))
        } else {
            None
        };
        while let Some(off) = prev {
            let older = start.checked_add(off).filter(|_| off < newest);
            let ok = match older {
                Some(off_at) => match self.good_block(off_at, at)? {
                    Ok((b, b_end)) => match IndexBlock::read(&b.block()) {
                        Ok(p)
                            if p.self_offset() == off
                                && (p.kind() == kind
                                    || (kind == IndexKind::Checkpoint
                                        && p.kind() == IndexKind::Final)) =>
                        {
                            if p.kind() == IndexKind::Final && final_met.is_none() {
                                final_met =
                                    self.close_after(start, off, b_end, at)?.map(|c| (off, c));
                            }
                            if p.kind() != kind {
                                kind = IndexKind::Final;
                                sorted = true;
                            }
                            lists.push(p.entries().collect());
                            prev = p.prev();
                            (newest, newest_at) = (off, off_at);
                            true
                        }
                        _ => false,
                    },
                    Err(_) => false,
                },
                None => false,
            };
            if !ok {
                chain_whole = false;
                break;
            }
        }
        if let Some((_, ((close, removed), offset, tail))) = final_met {
            piece.close = Some(close);
            piece.removed = removed;
            piece.close_error = None;
            piece.close_offset = Some(offset);
            piece.tail = Some(tail);
        }
        // the first block the oldest good index block lists
        let first = lists
            .last()
            .and_then(|oldest| oldest.iter().map(|e| e.offset).min());
        let mut entries: Vec<IndexEntry> = lists.into_iter().rev().flatten().collect();
        if !chain_whole {
            self.list_before(start, newest_at, first, &mut piece, &mut entries)?;
        }
        if sorted {
            entries.sort_by_key(|e| e.offset);
        }
        // full: no room for one more entry of the length this block states, which another writer's build may differ in
        if ix.kind() == IndexKind::Checkpoint
            && ix.len().saturating_add(ix.entry_len()) > INDEX_LEN_MAX
        {
            self.list_unlisted(start, at, &mut piece, &mut entries)?;
        }
        // the stretch after the checkpoint is read with the gap rules the piece's definitions state
        let mut walk = SessionState::new(Medium::File);
        if let Some(layout) = self.layout_of(start, &entries, at)? {
            walk.set_layout(&layout);
        }
        piece.entries = Some(entries);
        piece.after_checkpoint = Some((end, walk));
        piece.checkpoint_start = Some(at);
        self.scan_with(end, hi, piece, walk, after)
    }

    /// Add to `entries` (of the piece at `start`) those of the blocks between the last one they list and the newest
    /// checkpoint at `at`. A full checkpoint ([INDEX_LEN_MAX]) may leave some for the next one, which a
    /// crash, or an older writer, left unwritten. The last block listed is read again: its records may be listed in
    /// part.
    fn list_unlisted(
        &self,
        start: u64,
        at: u64,
        piece: &mut PieceInfo,
        entries: &mut Vec<IndexEntry>,
    ) -> R<(), S> {
        let end_of = |e: &IndexEntry| {
            let end = e.offset.checked_add(u64::from(e.len))?;
            start.checked_add(end).filter(|end| *end <= at)
        };
        let Some(last) = entries
            .iter()
            .filter(|e| end_of(e).is_some())
            .max_by_key(|e| e.offset)
            .copied()
        else {
            return Ok(());
        };
        let (Some(last_at), Some(last_end)) = (start.checked_add(last.offset), end_of(&last))
        else {
            return Ok(());
        };
        let mut walk = SessionState::new(Medium::File);
        if let Some(layout) = self.layout_of(start, entries, at)? {
            walk.set_layout(&layout);
        }
        // a damaged last block keeps the entries it has
        let whole = self.good_block(last_at, at)?.is_ok();
        let from = if whole { last_at } else { last_end };
        let found = PieceInfo::new(start, Found::Scan { scanned: 0 });
        let scanned = self.scan_with(from, at, found, walk, After::Listed)?;
        take_scanned(start, at, first_of(start, from, scanned), piece, entries);
        Ok(())
    }

    /// Add to `entries` (of the piece at `start`) those of the blocks before `first`, the offset in the piece of the
    /// first block listed by its oldest good index block at `at`: scanned, since the index block before that one
    /// doesn't read. The block at `first` is scanned again: its records may be listed in part. A whole close the scan
    /// met is `piece`'s, when it has none.
    fn list_before(
        &self,
        start: u64,
        at: u64,
        first: Option<u64>,
        piece: &mut PieceInfo,
        entries: &mut Vec<IndexEntry>,
    ) -> R<(), S> {
        let first = first
            .and_then(|off| start.checked_add(off))
            .filter(|first| *first < at);
        let to = match first {
            // a damaged first block keeps the entries it has
            Some(first) => self.good_block(first, at)?.map_or(first, |(_, end)| end),
            None => at,
        };
        let mut walk = SessionState::new(Medium::File);
        if let Some(layout) = self.layout_of(start, entries, at)? {
            walk.set_layout(&layout);
        }
        let found = PieceInfo::new(start, Found::Scan { scanned: 0 });
        let scanned = self.scan_with(start, to, found, walk, After::Listed)?;
        let p = first_of(start, start, scanned);
        // no final index in the good chain names a whole close: the newest whole close the scan met is in force
        if piece.close.is_none() && p.closed_end().is_some() {
            piece.close.clone_from(&p.close);
            piece.removed.clone_from(&p.removed);
            piece.close_error = None;
            piece.close_offset = p.close_offset;
            piece.tail = p.tail;
        }
        take_scanned(start, at, p, piece, entries);
        Ok(())
    }

    /// The close record right after the final index block at `final_off` in the piece at `start` (ending at
    /// `final_end` in the source, within `hi`) with its tail, when both read whole and the close names that final
    /// index: the close in force, the one checkpoints after it were written on after.
    fn close_after(
        &self,
        start: u64,
        final_off: u64,
        final_end: u64,
        hi: u64,
    ) -> R<Option<WholeClose>, S> {
        let Ok((cb, close_end)) = self.good_block(final_end, hi)? else {
            return Ok(None);
        };
        let Ok(c) = CloseBlock::read(&cb.block()) else {
            return Ok(None);
        };
        let close = c.close();
        if close.final_index != Some(final_off) {
            return Ok(None);
        }
        let Ok((tb, _)) = self.good_block(close_end, hi)? else {
            return Ok(None);
        };
        let Ok(tail) = Tail::read(tb.block().bytes()) else {
            return Ok(None);
        };
        let close_off = since(final_end, start);
        let whole = tail.ends(&close, close_off)
            && u64::from(tail.close_len) == since(close_end, final_end);
        Ok(whole.then(|| {
            (
                ((close, c.tracks().collect()), c.removed().collect()),
                close_off,
                tail,
            )
        }))
    }

    /// The newest [Layout] the blocks of definitions among `entries` (of the piece at `start`, within `hi`) state.
    /// Each block is read once, newest first, within [LAYOUT_READ_MAX] bytes: a hostile index naming one big
    /// block many times costs one read.
    fn layout_of(&self, start: u64, entries: &[IndexEntry], hi: u64) -> R<Option<Layout>, S> {
        let mut offsets: Vec<(u64, u32)> = entries
            .iter()
            .filter(|e| {
                e.state()
                    .is_some_and(|s| s.slot == crate::state::Slot::Layout)
            })
            .map(|e| (e.offset, e.len))
            .collect();
        offsets.sort_unstable();
        offsets.dedup_by_key(|(o, _)| *o);
        let mut budget = LAYOUT_READ_MAX.get();
        for (offset, len) in offsets.into_iter().rev() {
            let Some(left) = budget.checked_sub(u64::from(len)) else {
                break;
            };
            budget = left;
            let Some(at) = start.checked_add(offset) else {
                continue;
            };
            if let Ok((b, _)) = self.good_block(at, hi)?
                && let Some(layout) = crate::walk::layout_in(&b.block())
            {
                return Ok(Some(layout));
            }
        }
        Ok(None)
    }

    /// The newest good index block that starts in `lo..below` and ends within `hi`, where it starts and ends; looked
    /// for backwards [WINDOW] bytes at a time.
    fn newest_index(&self, hi: u64, lo: u64, below: u64) -> R<Option<(u64, OwnedBlock, u64)>, S> {
        // a magic starting just before a window's end reaches into the next window's bytes
        const MAGIC_REST: usize = MAGIC.len() - 1;
        let mut end = below.min(hi);
        while end > lo {
            let from = end.saturating_sub(wide(WINDOW)).max(lo);
            let to = end.saturating_add(wide(MAGIC_REST)).min(hi);
            let win = self.read(from, read_len(to.saturating_sub(from), WINDOW + MAGIC_REST))?;
            let starts = read_len(end.saturating_sub(from), WINDOW);
            for i in (0..starts).rev() {
                if !win.get(i..).is_some_and(|w| w.starts_with(&MAGIC)) {
                    continue;
                }
                let Some(at) = from.checked_add(wide(i)) else {
                    continue;
                };
                let Ok((bytes, end)) = self.block_bytes(at, hi, INDEX_LEN_MAX)? else {
                    continue;
                };
                let index = le_u8(&bytes, 4) == Some(VERSION)
                    && le_u8(&bytes, 5).map(BlockKind::from_u8) == Some(BlockKind::Index);
                if !index {
                    continue;
                }
                if let Ok(b) = OwnedBlock::read(bytes) {
                    return Ok(Some((at, b, end)));
                }
            }
            end = from;
        }
        Ok(None)
    }

    /// Read blocks one after the other from `from` to `hi` into `piece`, starting a new piece at a piece head and
    /// closing one at a tail; stops at the first block that isn't good.
    fn scan(&self, from: u64, hi: u64, piece: PieceInfo) -> R<Vec<PieceInfo>, S> {
        self.scan_with(from, hi, piece, SessionState::new(Medium::File), After::End)
    }

    /// [Self::scan] keeping to the sessions `walk` takes, reading past gaps its layout allows; `after` says what
    /// follows `hi`.
    fn scan_with(
        &self,
        from: u64,
        hi: u64,
        mut piece: PieceInfo,
        mut walk: SessionState,
        after: After,
    ) -> R<Vec<PieceInfo>, S> {
        let mut out = Vec::new();
        let mut at = from;
        piece.end = piece.end.max(from);
        // offset in the piece of the last block taken that is in the seq order: the one a replacement replaces
        let mut last_counted: Option<u64> = None;
        // the blocks marked FLAG_WITH_NEXT since the last block taken without it ([runs])
        let mut runs = runs::Runs::new();
        while at < hi {
            let mut replaces = false;
            let got = self.good_block(at, hi)?;
            let taken = match got {
                Ok((b, end)) => match walk.verdict(&b.block(), true) {
                    Verdict::Take => Some((b, end)),
                    // the same block again: dropped
                    Verdict::Duplicate { same: true } => {
                        at = end;
                        piece.end = at;
                        continue;
                    }
                    // other bytes under the same id: the later copy wins
                    Verdict::Duplicate { same: false } => {
                        replaces = true;
                        piece.replaced.push(at);
                        Some((b, end))
                    }
                    Verdict::Stale(_) | Verdict::Backwards { .. } => None,
                },
                Err(_) => None,
            };
            // a block of another version that goes on with the data starts a piece of that version: its blocks
            // would read as ones this reader skips; stale data of another version is judged by its session first
            if let Some((b, _)) = &taken
                && !b.block().version_known()
            {
                if replaces {
                    piece.replaced.pop();
                }
                runs.drop_torn(&mut piece);
                if piece.end > piece.start {
                    set_scanned(&mut piece, since(at, from));
                    piece.settle_close();
                    out.push(piece);
                }
                let mut other = PieceInfo::new(at, Found::Scan { scanned: 0 });
                other.version = Some(b.block().version);
                other.end = hi;
                set_scanned(&mut other, since(hi, from));
                out.push(other);
                return Ok(out);
            }
            let Some((ob, end)) = taken else {
                if let Some(next) = self.past_gap(at, hi, &walk)?
                    && let Some(len) = next.checked_sub(at)
                {
                    runs.damaged(&mut piece);
                    piece.gaps.push((at, len));
                    at = next;
                    continue;
                }
                // on a raw medium blank space longer than a gap is the end, whatever follows it
                let end = match walk.medium {
                    Medium::File => hi,
                    Medium::Raw => at.saturating_add(walk.gap_max()).saturating_add(1).min(hi),
                };
                if !self.blank(at, end)? {
                    piece.cut = Some(at);
                    piece.cut_walk = Some(walk);
                }
                break;
            };
            let block = ob.block();
            walk.take(&block);
            if replaces && let Some(gone) = last_counted {
                runs.forget(&mut piece, gone);
            }
            // the piece starts at or before every block of it the scan takes
            let in_piece = at.checked_sub(piece.start);
            if !is_free(&block) {
                last_counted = in_piece;
            }
            match block.kind {
                // the writer's own blocks, never written inside a run: it ended whole
                BlockKind::Close | BlockKind::CloseSummary | BlockKind::Index => {
                    runs.end_whole(&mut piece);
                    if let Some(k) = crate::index::unknown_kind(&block) {
                        piece.unknown_index = Some(k);
                    }
                }
                k if crate::index::is_structural(k) => runs.drop_torn(&mut piece),
                _ => {}
            }
            match block.kind {
                BlockKind::PieceHead if at != piece.start => {
                    set_scanned(&mut piece, since(at, from));
                    piece.settle_close();
                    out.push(piece);
                    piece = PieceInfo::new(at, Found::Scan { scanned: 0 });
                    last_counted = None;
                    piece.take_head(&block);
                }
                BlockKind::PieceHead => piece.take_head(&block),
                BlockKind::Close => piece.meet_close(&block, in_piece),
                BlockKind::Tail => {
                    // the tail of the close just met, ending at it; another tail is not this close's
                    piece.tail = Tail::read(block.bytes())
                        .ok()
                        .filter(|t| piece.ends_close(t, in_piece));
                    if self.appended_after(&piece, at, end, hi)?
                        || self.torn_after(&piece, end, hi)?
                    {
                        // written on after this close, or bytes a crash tore there: the same piece goes on
                        at = end;
                        piece.end = at;
                        continue;
                    }
                    piece.end = end;
                    set_scanned(&mut piece, since(end, from));
                    piece.settle_close();
                    out.push(piece);
                    piece = PieceInfo::new(end, Found::Scan { scanned: 0 });
                    last_counted = None;
                    at = end;
                    continue;
                }
                _ => runs.take(&mut piece, (at, end), in_piece, &block),
            }
            // a piece of a level this build refuses is read no further, as one of another version
            if block.kind == BlockKind::PieceHead
                && piece.head_read().and_then(HeadRead::refused).is_some()
            {
                piece.end = hi;
                set_scanned(&mut piece, since(hi, from));
                piece.settle_close();
                out.push(piece);
                return Ok(out);
            }
            at = end;
            piece.end = at;
        }
        match after {
            After::End => runs.drop_torn(&mut piece),
            // the blocks the run goes on with are listed
            After::Listed if at >= hi => runs.end_whole(&mut piece),
            After::Listed => runs.damaged(&mut piece),
        }
        let scanned = since(piece.end.max(at), from);
        set_scanned(&mut piece, scanned);
        piece.settle_close();
        if piece.end > piece.start || piece.cut.is_some() || out.is_empty() {
            out.push(piece);
        }
        Ok(out)
    }

    /// Whether the good block at `end` (within `hi`) is an append head going on from the close record and the tail at
    /// `tail_at` of `piece`: a writer wrote on after them, and the piece goes on.
    fn appended_after(&self, piece: &PieceInfo, tail_at: u64, end: u64, hi: u64) -> R<bool, S> {
        let Some((close, close_at)) = closed_unlinked(piece, end) else {
            return Ok(false);
        };
        let Some(tail_off) = tail_at.checked_sub(piece.start) else {
            return Ok(false);
        };
        if hi.saturating_sub(end) < wide(APPEND_HEAD_LEN) {
            return Ok(false);
        }
        Ok(match self.good_block(end, hi)? {
            Ok((b, _)) => AppendHead::read(&b.block())
                .is_ok_and(|h| h.follows(close_at, tail_off, &close.hash)),
            Err(_) => false,
        })
    }

    /// Whether bytes follow the whole tail ending at `end` of `piece`, a close naming no next piece, and don't read as
    /// a block: an append a crash tore (its append head cut, or junk where a writer was to write on). They are the
    /// piece's unclosed tail, never a piece of their own: only a piece head starts one after a close naming none.
    fn torn_after(&self, piece: &PieceInfo, end: u64, hi: u64) -> R<bool, S> {
        if end >= hi || closed_unlinked(piece, end).is_none() {
            return Ok(false);
        }
        Ok(self.good_block(end, hi)?.is_err())
    }

    /// Where the session's data goes on past the blank or bad stretch at `at` within `walk`'s gap rules: the first
    /// non-blank byte or a resume boundary holding a block that [resumes](SessionState::resumes) the walk; None when
    /// nothing does (or the layout allows no gaps), so the stretch is the end of data. Each place costs a header
    /// read; at most [GAP_CHECKS_MAX] whose header [may resume](SessionState::may_resume) the walk are read whole.
    fn past_gap(&self, at: u64, hi: u64, walk: &SessionState) -> R<Option<u64>, S> {
        let reach = walk.gap_max().min(hi.saturating_sub(at));
        if reach == 0 {
            return Ok(None);
        }
        // a block starts with its magic: blank places hold none
        let Some(first) = self.non_blank(at, at.saturating_add(reach))? else {
            return Ok(None);
        };
        let candidates = Some(first)
            .filter(|f| *f > at)
            .into_iter()
            .chain(walk.probes(at, first));
        let mut checks = 0;
        for c in candidates {
            if hi.saturating_sub(c) < wide(HEADER_LEN) {
                break;
            }
            let Some(head) = Head::read(&self.read(c, HEADER_LEN)?) else {
                continue;
            };
            if !walk.may_resume(&head) {
                continue;
            }
            if checks == GAP_CHECKS_MAX {
                break;
            }
            checks = checks.saturating_add(1);
            if let Ok((b, _)) = self.good_block(c, hi)?
                && walk.resumes(&b.block())
            {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }

    /// The first byte from `at` to `end` that isn't blank, read [WINDOW] bytes at a time.
    fn non_blank(&self, mut at: u64, end: u64) -> R<Option<u64>, S> {
        while let Some(left) = end.checked_sub(at).filter(|n| *n > 0) {
            let n = read_len(left, WINDOW);
            let bytes = self.read(at, n)?;
            if let Some(i) = bytes.iter().position(|b| !crate::is_blank(*b)) {
                return Ok(at.checked_add(wide(i)));
            }
            // n is at most left: at stays within end
            at = at.saturating_add(wide(n));
        }
        Ok(None)
    }

    /// Whether everything from `at` to `hi` is blank ([crate::is_blank]: preallocated space, an erased medium): the
    /// end, not damage.
    fn blank(&self, at: u64, hi: u64) -> R<bool, S> {
        Ok(self.non_blank(at, hi)?.is_none())
    }

    /// Every block of piece `i` its index or scan knows, in file order; offsets from the piece's start. Entries
    /// that overlap, but for a block's state records, are refused ([IndexError::BadEntries]): from a final index,
    /// checkpoints or a scan alike.
    pub fn entries(&self, i: usize) -> R<Vec<IndexEntry>, S> {
        self.entries_in(self.piece(i)?)
    }

    /// [Self::entries] of piece `p`.
    fn entries_in(&self, p: &PieceInfo) -> R<Vec<IndexEntry>, S> {
        let mut out = self.held_or_read(
            p,
            |held| Ok(held.to_vec()),
            || {
                let mut out = Vec::new();
                self.for_final(p, |ix| {
                    out.extend(ix.entries());
                })?;
                Ok(out)
            },
        )?;
        self.name_relisted(p, &mut out)?;
        in_order(p, out)
    }

    /// The blocks of track `track_id` in piece `i` (0: record blocks of data, [STATE_TRACK_ID](crate::index::STATE_TRACK_ID):
    /// state records, one entry each), in file order. A closed piece
    /// reads only the final index's head and that track's entries.
    ///
    /// A grid track's entries include its overview chunks ([IndexEntry::level] not 0, [grid](crate::grid#overviews)):
    /// a caller after the chunks as written skips them, as [Self::series_timeline] and [Self::grid_tiles] do.
    ///
    /// The range relation of a track never decreases ([RelationIndex::Range](crate::RelationIndex::Range) is only on a
    /// monotone relation): each chunk's range starts at or above the top of the range before it of its track number,
    /// but at a chunk marked as a break ([IndexEntry::relation_break]); else [ReadError::RelationOrder].
    pub fn track_entries(&self, i: usize, track_id: TrackId) -> R<Vec<IndexEntry>, S> {
        let p = self.piece(i)?;
        let entries = self.track_entries_unordered(p, track_id)?;
        ranges_in_order(p, &entries)?;
        Ok(entries)
    }

    /// The breaks of the monotone relations of track `track_id` owned by `owner` over the pieces in order: each chunk
    /// marked [FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK), by its piece and its index entry (where it lies, its
    /// first item, its range). A lookup by a monotone relation's value holds within the stretch between two breaks;
    /// one that spans a break may find the value on both sides of it.
    pub fn relation_breaks(
        &self,
        track_id: TrackId,
        owner: OwnerId,
    ) -> R<Vec<(usize, IndexEntry)>, S> {
        let mut out = Vec::new();
        for i in 0..self.pieces.len() {
            let numbers = self.numbers_of(i, track_id, owner)?;
            out.extend(
                self.track_entries(i, track_id)?
                    .into_iter()
                    .filter(|e| e.kind == BlockKind::Events && e.relation_break)
                    .filter(|e| e.track().is_some_and(|t| numbers.takes(t)))
                    .map(|e| (i, e)),
            );
        }
        Ok(out)
    }

    /// The blocks of one list of track `track_id` in piece `i`, the entries of one block kind, summary tree and level
    /// (`key`), in file order: [Self::track_entries] of that list alone. A closed piece reads only the final index's
    /// head and that list's entries.
    pub fn list_entries(&self, i: usize, track_id: TrackId, key: ListKey) -> R<Vec<IndexEntry>, S> {
        let p = self.piece(i)?;
        let entries = self.entries_of(p, pages::Lists::One(track_id, key))?;
        ranges_in_order(p, &entries)?;
        Ok(entries)
    }

    /// [Self::track_entries] of piece `p`, the ranges unchecked.
    fn track_entries_unordered(&self, p: &PieceInfo, track_id: TrackId) -> R<Vec<IndexEntry>, S> {
        self.entries_of(p, pages::Lists::Track(track_id))
    }

    /// The entries of the lists `which` in piece `p`, in file order; the ranges unchecked. A closed piece reads the
    /// lists' entries in each final index block at once: they lie back to back.
    fn entries_of(&self, p: &PieceInfo, which: pages::Lists) -> R<Vec<IndexEntry>, S> {
        let out = self.by_index(
            p,
            |held| Ok(held.iter().filter(|e| which.hold(e)).copied().collect()),
            || self.final_entries(p, which),
        )?;
        in_order(p, out)
    }

    /// The entries of the lists `which` in the final index blocks of closed piece `p`, newest block first.
    fn final_entries(&self, p: &PieceInfo, which: pages::Lists) -> R<Vec<IndexEntry>, S> {
        let mut out = Vec::new();
        for (off, head) in self.final_chain(p)?.iter() {
            let off = *off;
            let ix = IndexBlock::read_head(head).map_err(ReadError::Index)?;
            let lists: Vec<TrackList> = which.of(&ix);
            if let (Some(first), Some(last)) = (lists.first(), lists.last()) {
                let (from, _) = ix.list_range(first);
                let (last_from, last_n) = ix.list_range(last);
                // a track's entries lie in the index block
                let n = last_from
                    .checked_add(last_n)
                    .and_then(|end| end.checked_sub(from))
                    .filter(|n| *n <= MAX_BLOCK_LEN)
                    .ok_or(ReadError::Index(IndexError::BadEntries))?;
                let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
                for list in &lists {
                    let (at, n) = ix.list_range(list);
                    let part = at
                        .checked_sub(from)
                        .and_then(|a| bytes.get(a..a.checked_add(n)?))
                        .ok_or(ReadError::Index(IndexError::BadEntries))?;
                    out.extend(ix.list_entries(list, part).map_err(ReadError::Index)?);
                }
            }
        }
        Ok(out)
    }

    /// The heads of the final index blocks of closed piece `p` with their offsets, newest first, as the chain goes back
    /// from the close: kept in `p` after the first walk, up to [FINAL_HEAD_BYTES_KEPT_MAX]. A head that isn't a final
    /// index's at its offset is [IndexError::BadHead].
    fn final_chain<'p>(&self, p: &'p PieceInfo) -> R<Cow<'p, [FinalHead]>, S> {
        if let Some(kept) = p.final_heads.0.get() {
            return Ok(Cow::Borrowed(kept));
        }
        let mut out = Vec::new();
        let mut bytes = 0usize;
        let mut at = p.close.as_ref().and_then(|(f, _)| f.final_index);
        while let Some(off) = at {
            let head = self.final_head(p, off)?;
            let ix = IndexBlock::read_head(&head).map_err(ReadError::Index)?;
            if ix.kind() != IndexKind::Final || ix.self_offset() != off {
                return Err(ReadError::Index(IndexError::BadHead));
            }
            at = ix.prev().filter(|p| *p < off);
            bytes = bytes.saturating_add(head.len());
            out.push((off, head));
        }
        if bytes > FINAL_HEAD_BYTES_KEPT_MAX {
            return Ok(Cow::Owned(out));
        }
        Ok(Cow::Borrowed(p.final_heads.0.get_or_init(|| out)))
    }

    /// The bytes of the head of the index block at `off` in piece `p` ([IndexBlock::read_head]), read alone.
    fn final_head(&self, p: &PieceInfo, off: u64) -> R<Vec<u8>, S> {
        let abs = in_piece(p, off, HEAD_LEN_PREFIX)?;
        let header = self.read(abs, HEAD_LEN_PREFIX)?;
        let head_len = IndexBlock::head_len(&header).map_err(ReadError::Index)?;
        in_piece(p, off, head_len)?;
        self.read(abs, head_len)
    }

    /// Call `f` with each final index block of closed piece `p`, newest first.
    fn for_final(&self, p: &PieceInfo, mut f: impl FnMut(&IndexBlock<'_>)) -> R<(), S> {
        let mut at = p.close.as_ref().and_then(|(fin, _)| fin.final_index);
        while let Some(off) = at {
            let abs = in_piece(p, off, HEADER_LEN)?;
            let b = match self.good_block(abs, p.end)? {
                Ok((b, _)) => b,
                Err(error) => return Err(ReadError::Block { offset: abs, error }),
            };
            let ix = IndexBlock::read(&b.block()).map_err(ReadError::Index)?;
            if ix.kind() != IndexKind::Final || ix.self_offset() != off {
                return Err(ReadError::Index(IndexError::BadHead));
            }
            f(&ix);
            at = ix.prev().filter(|p| *p < off);
        }
        Ok(())
    }

    /// Read the bytes of the block of `entry` in piece `i` into `buf`, unchecked; gives where it lies in the source.
    pub(crate) fn read_bytes(&self, i: usize, entry: &IndexEntry, buf: &mut Vec<u8>) -> R<u64, S> {
        let (offset, len) = self.place(i, entry)?;
        buf.resize(len, 0);
        self.src.read_at(offset, buf).map_err(ReadError::Source)?;
        Ok(offset)
    }

    /// The entries of track `track_id` of `owner` in piece `i`, in file order.
    pub(crate) fn owned_entries(
        &self,
        i: usize,
        track_id: TrackId,
        owner: OwnerId,
    ) -> R<Vec<IndexEntry>, S> {
        let numbers = self.numbers_of(i, track_id, owner)?;
        let mut entries = self.track_entries(i, track_id)?;
        entries.retain(|e| e.track().is_some_and(|t| numbers.takes(t)));
        Ok(entries)
    }

    /// Read the block of `entry` in piece `i` into `buf` and check it, its payload as [OpenOptions::check_payloads]
    /// says ([Block::checked] tells which). Only the entry's offset and length are used: what the block holds is the
    /// caller's to compare with the entry ([Self::read_chunk_head] compares a chunk's).
    pub fn read_block<'b>(
        &self,
        i: usize,
        entry: &IndexEntry,
        buf: &'b mut Vec<u8>,
    ) -> R<Block<'b>, S> {
        let offset = self.read_bytes(i, entry, buf)?;
        self.read_payload(buf)
            .map_err(|error| ReadError::Block { offset, error })
    }

    /// Read `buf.len()` bytes of the block of `entry` in piece `i`, from byte `at` of the block, unchecked: the caller
    /// checked the block's head and knows where its bytes lie. Refused past the entry's length.
    pub(crate) fn read_in_block(
        &self,
        i: usize,
        entry: &IndexEntry,
        at: usize,
        buf: &mut [u8],
    ) -> R<(), S> {
        let (offset, len) = self.place(i, entry)?;
        let end = at.checked_add(buf.len()).filter(|end| *end <= len);
        let Some(_) = end else {
            return Err(ReadError::Block {
                offset,
                error: BlockError::Short {
                    needed: at.saturating_add(buf.len()),
                },
            });
        };
        let from = offset.saturating_add(crate::chunk::len_u64(at));
        self.src.read_at(from, buf).map_err(ReadError::Source)
    }

    /// A block read for the caller: its payload checked as [OpenOptions::check_payloads] says.
    fn read_payload<'b>(&self, bytes: &'b [u8]) -> Result<Block<'b>, BlockError> {
        if self.check_payloads {
            Block::read(bytes)
        } else {
            Block::read_unverified(bytes)
        }
    }

    /// Whether the reader checks the CRCs over the payloads it reads ([OpenOptions::check_payloads] for its source).
    pub fn checks_payloads(&self) -> bool {
        self.check_payloads
    }

    /// Read the head of the chunk block of `entry` in piece `i`, using `buf`: its header, then its bytes up to the
    /// payload, head CRC and ranges checked ([ChunkHead::read_head]). The payload is neither read nor checked, so a
    /// series' grids cost a few hundred bytes per chunk, not its samples. A head other than the one the entry names
    /// (kind, track id and number, first item, count) is refused ([IndexError::BadEntries]).
    pub fn read_chunk_head(
        &self,
        i: usize,
        entry: &IndexEntry,
        buf: &mut Vec<u8>,
    ) -> R<ChunkHead, S> {
        let (offset, len) = self.place(i, entry)?;
        let block = |error| ReadError::Block { offset, error };
        if len < CHUNK_HEAD_PREFIX {
            return Err(block(BlockError::Short {
                needed: CHUNK_HEAD_PREFIX,
            }));
        }
        buf.resize(CHUNK_HEAD_PREFIX, 0);
        self.src.read_at(offset, buf).map_err(ReadError::Source)?;
        // the entry's length bounds the read, as in read_block: the block lies within it
        let n = block_len(buf).map_err(block)?;
        if n > len {
            return Err(block(BlockError::Short { needed: n }));
        }
        let head_len = ChunkHead::head_len(buf).map_err(block)?;
        // head_len is within the block, whose length is within the piece
        buf.resize(head_len, 0);
        self.src.read_at(offset, buf).map_err(ReadError::Source)?;
        let head = ChunkHead::read_head(buf).map_err(block)?;
        if !entry.names_chunk(&head) {
            return Err(ReadError::Index(IndexError::BadEntries));
        }
        Ok(head)
    }

    /// The timeline of the series track `track_id` in piece `i`, of `period` ticks per sample, from its index entries,
    /// reading a chunk's head ([Self::read_chunk_head]) only where the entries don't say its grid.
    ///
    /// A closed piece's final index states the track's stretches ([Self::series_stretches]): the timeline is those
    /// stretches, so such a piece reads its stretch rows only, neither the track's entries nor a head. A stretch
    /// whose ticks don't fit its grid, or that the timeline refuses, is not taken: the piece is read by its entries,
    /// each chunk taking its grid from the stretch that holds it ([Self::verify] holds the stretches against the
    /// chunks). Elsewhere, the entries are taken in sample order, each tile on its own, and each chunk goes on from
    /// the grid of the chunk of its tile before it by the rule of [GridFollow]: a head is read only at a mark
    /// ([IndexEntry::grid_start]), the first chunk of the piece, lost samples, a chunk out of file order or ticks that
    /// don't fit, so over a long recording the heads read are its grids, not its chunks. A mark left out may keep a
    /// chunk's first and last tick, so the ticks don't guard against it: [Self::verify] does. In a piece a scan read,
    /// the entries of a grid track may carry no tile number: such a chunk's head is read for its tile, the layout
    /// being the track definition's at its first entry.
    ///
    /// A chunk whose head is damaged, or out of line with its neighbours, is left out with its error beside the
    /// timeline, as a lost chunk: the samples around it keep their grid. An index that can't be read, or a failing
    /// source, is an error.
    pub fn series_timeline(
        &self,
        i: usize,
        track_id: TrackId,
        period: Ratio64,
    ) -> R<Timeline<S>, S> {
        let stretches = self.timeline_stretches(i, track_id)?;
        if let Some(timeline) = stretches::timeline_of(&stretches, period) {
            return Ok((timeline, Vec::new()));
        }
        let start = self.piece(i)?.start;
        let mut entries: Vec<IndexEntry> = self
            .track_entries(i, track_id)?
            .into_iter()
            // overview chunks repeat the time runs of the chunks they summarise
            .filter(|e| e.kind == BlockKind::Series && e.level == 0)
            .collect();
        entries.sort_by_key(|e| e.first_item);
        let mut buf = Vec::new();
        let mut errors = Vec::new();
        let mut timeline = SeriesTimeline::new(period);
        // by tile: the grid followed through the entries
        let mut follows: BTreeMap<Option<u128>, GridFollow> = BTreeMap::new();
        // a final index gives each entry of a grid track its tile number: only a scan's entries may lack one
        let scanned = self.piece(i)?.held().is_some();
        let tiled = match entries.first().filter(|_| scanned) {
            Some(e) => self
                .layout_at(i, track_id, e, &mut BTreeMap::new())?
                .filter(|l| l.axes() > 0),
            None => None,
        };
        for e in &entries {
            let offset = start.saturating_add(e.offset);
            // an entry of a grid track a scan made doesn't say its tile: its head does
            let head = match (tiled, e.tile) {
                (Some(_), None) => Some(self.read_chunk_head(i, e, &mut buf)),
                _ => None,
            };
            let tile = match (&tiled, &head) {
                (Some(l), Some(Ok(h))) => l.pack(&h.tile),
                _ => e.tile,
            };
            let span = EntrySpan::from(e);
            let follow = follows.entry(tile).or_default();
            let went_on = stretches::listed_grid(&stretches, e, period)
                .or_else(|| follow.goes_on(period, &span))
                .filter(|_| head.is_none());
            let (grid, count) = match went_on {
                Some(went_on) => went_on,
                None => match head.unwrap_or_else(|| self.read_chunk_head(i, e, &mut buf)) {
                    Ok(h) => match SeriesGrid::of_chunk(&h, period) {
                        Ok(grid) => (grid, h.count),
                        Err(error) => {
                            follow.lost();
                            errors.push(ReadError::Series { offset, error });
                            continue;
                        }
                    },
                    Err(error) => {
                        follow.lost();
                        errors.push(match error {
                            // the index names another chunk than the one there: it is damaged
                            ReadError::Index(IndexError::BadEntries) => ReadError::Block {
                                offset,
                                error: BlockError::NotChunk,
                            },
                            ReadError::Block { offset, error } => {
                                ReadError::Block { offset, error }
                            }
                            other => return Err(other),
                        });
                        continue;
                    }
                },
            };
            match timeline.push(e.first_item, count, grid) {
                Ok(()) => follow.took(grid, &span),
                Err(error) => {
                    follow.lost();
                    errors.push(ReadError::Series { offset, error });
                }
            }
        }
        Ok((timeline, errors))
    }

    /// Where the block of `entry` in piece `i` starts in the source, and its length: at most [MAX_BLOCK_LEN] and
    /// within the piece.
    fn place(&self, i: usize, entry: &IndexEntry) -> R<(u64, usize), S> {
        let p = self.piece(i)?;
        let at = p.start.saturating_add(entry.offset);
        // a block is never longer: the entry is damaged
        let Some(len) = usize::try_from(entry.len)
            .ok()
            .filter(|len| *len <= MAX_BLOCK_LEN)
        else {
            return Err(ReadError::Block {
                offset: at,
                error: BlockError::BadLength(entry.len),
            });
        };
        let Ok(offset) = in_piece::<S::Error>(p, entry.offset, len) else {
            return Err(ReadError::Block {
                offset: at,
                error: BlockError::Short { needed: len },
            });
        };
        Ok((offset, len))
    }

    /// Whether closed piece `i` holds up as a whole: its bytes before its close record hash to the close's content
    /// hash (each block that reads whole as it is, a chunk's payload by its hash, other bytes as they are,
    /// [piece](crate::piece) docs); its final index and the blocks walked are the same set: each block walked that
    /// its writer lists has exactly the entries its writer made of it, field for field (offset, length, kind, track,
    /// items, ticks, a chunk's unit hash of its bytes and its range relation's range from its column), but a
    /// byte-identical copy of the listed block before it; each entry names a block walked, or a block that doesn't
    /// read whole in bytes no block explains, ending before the close and before the next block walked; and each
    /// close row states the hash its track's blocks fold to from the head row's, or says it incomplete exactly where
    /// a damaged block kept or the head leaves units out. The strict check of what [Self::range_hash] takes from the
    /// index unread. Each monotone relation of a track starts each chunk at or above the chunk before it in the piece,
    /// but at a chunk marked [FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK): else [ReadError::RelationOrder]. Each
    /// series chunk of level 0 after one of its track and tile in the piece is marked
    /// [FLAG_GRID_START](crate::FLAG_GRID_START) exactly where its grid or scale isn't that chunk's: else
    /// [ReadError::GridStart].
    ///
    /// The final index is read as the piece is walked, its lists merged in file order: verify holds a place per list
    /// and the entries of one block, whatever the piece's size. A final index of more than [VERIFY_LISTS_MAX] lists
    /// names more than a writer gives a piece: it doesn't hold. The stretches
    /// it states ([Self::series_stretches]) must be those of the series chunks walked: each such chunk of a track
    /// whose stretches are stated lies in one, on its grid, and the chunks cover each whole. Verify holds them, at most
    /// [VERIFY_STRETCHES_MAX].
    ///
    /// A close naming a final index of a kind this build doesn't read ([Verification::final_unknown]): the blocks are
    /// checked against the hashes, the track rows and their order, each block taken as its writer lists it.
    ///
    /// The check ends at the close in force. The result says where: what it checked, and the bytes after it that no
    /// close covers ([Verification::unchecked]).
    pub fn verify(&self, i: usize) -> R<Verification, S> {
        let held = self.verify_counted(i)?;
        let p = self.piece(i)?;
        let (Some((close, _)), Some(at)) = (&p.close, p.close_offset) else {
            return Err(ReadError::Unclosed);
        };
        let checked_end = p.closed_end().unwrap_or_else(|| p.start.saturating_add(at));
        let hi = self.stretch_end(i);
        Ok(Verification {
            holds: held.holds,
            integrity: self.head_of(p)?.integrity(),
            close: (at, close.hash),
            stretches: self.closes(i)?.len(),
            checked_end,
            unchecked: (hi > checked_end).then_some(checked_end..hi),
            final_unknown: close.final_unknown,
        })
    }

    /// Where the stretch of the byte source that piece `i` may hold ends: the next piece's start, or the source's
    /// length.
    fn stretch_end(&self, i: usize) -> u64 {
        self.pieces
            .get(i.saturating_add(1))
            .map_or(self.len, |n| n.start)
    }

    /// The bytes of piece `i`'s stretch of the byte source that its close in force doesn't cover, their place in the
    /// source: an unclosed tail (a writer writing on after the close, or one a crash stopped), bytes after a tail that
    /// read as no block, or the whole stretch of a piece without a close. None when the close in force ends the
    /// stretch. A reader that opened the source sees what it held then: a source that grew since has a
    /// [ByteSource::size] past [Self::len], and a new open reads the growth.
    pub fn unclosed(&self, i: usize) -> R<Option<core::ops::Range<u64>>, S> {
        let p = self.piece(i)?;
        let from = p.closed_end().unwrap_or(p.start);
        let hi = self.stretch_end(i);
        Ok((hi > from).then_some(from..hi))
    }

    /// The body of the summary block the close in force of piece `i` names ([Close::summary]), read into `buf`; None
    /// when it names none. Two reads past the tail: the close record is in hand, the block is read whole. A block
    /// that doesn't lie before the close record, isn't a summary block, fails its CRC or holds more than
    /// [CLOSE_SUMMARY_MAX](crate::piece::CLOSE_SUMMARY_MAX) bytes is refused.
    pub fn close_summary<'b>(&self, i: usize, buf: &'b mut Vec<u8>) -> R<Option<&'b [u8]>, S> {
        let p = self.piece(i)?;
        let (Some((close, _)), Some(close_at)) = (&p.close, p.close_offset) else {
            return Ok(None);
        };
        let Some((at, len)) = close.summary else {
            return Ok(None);
        };
        let bad = || ReadError::Index(IndexError::Invalid("a summary block the close names"));
        // a length read from the file: a summary block's at most, and the block before the close record
        let len = crate::FromFile::new(len)
            .at_most(
                crate::piece::CLOSE_SUMMARY_MAX
                    .saturating_add(HEADER_LEN)
                    .saturating_add(crate::CRC_LEN),
            )
            .ok()
            .ok_or_else(bad)?;
        if at.checked_add(wide(len)).is_none_or(|end| end > close_at) {
            return Err(bad());
        }
        let offset = in_piece(p, at, len)?;
        buf.resize(len, 0);
        self.src.read_at(offset, buf).map_err(ReadError::Source)?;
        let b = Block::read(buf).map_err(|error| ReadError::Block { offset, error })?;
        let body = crate::piece::close_summary_body(&b).ok_or_else(bad)?;
        Ok(Some(body))
    }

    /// The entries of piece `i` that its close in force covers: every block its index or scan knows before that
    /// close record, in file order. The blocks of an unclosed tail after it are left out; a piece without a close in
    /// force has none.
    pub fn closed_entries(&self, i: usize) -> R<Vec<IndexEntry>, S> {
        let p = self.piece(i)?;
        let Some(at) = p.close_offset.filter(|_| p.closed_end().is_some()) else {
            return Ok(Vec::new());
        };
        let mut out = self.entries(i)?;
        out.retain(|e| e.offset < at);
        Ok(out)
    }

    /// The close records of piece `i`, oldest first, each with its offset in the piece: the last good one
    /// ([PieceInfo::close]) and those before it, each named by the next ([Close::prev]). The walk back stops at a
    /// close record that doesn't read or doesn't lie before the one naming it: those after it are given.
    pub fn closes(&self, i: usize) -> R<Vec<(u64, Close)>, S> {
        let p = self.piece(i)?;
        let (Some((last, _)), Some(at)) = (&p.close, p.close_offset) else {
            return Ok(Vec::new());
        };
        let mut out = vec![(at, *last)];
        let mut prev = last.prev;
        let mut below = at;
        // each close record lies before the one naming it: the walk ends within the piece's blocks
        while let Some(off) = prev.filter(|off| *off < below) {
            let Some(abs) = p.start.checked_add(off) else {
                break;
            };
            let Ok((b, _)) = self.good_block(abs, p.end)? else {
                break;
            };
            let Ok(c) = CloseBlock::read(&b.block()) else {
                break;
            };
            let close = c.close();
            out.push((off, close));
            prev = close.prev;
            below = off;
        }
        out.reverse();
        Ok(out)
    }

    /// [Self::verify] with what its replay cost.
    pub(crate) fn verify_counted(&self, i: usize) -> R<verify::Verified, S> {
        let p = self.piece(i)?;
        let (Some((fin, rows)), Some(end)) = (&p.close, p.close_offset) else {
            return Err(ReadError::Unclosed);
        };
        // the closes before the last, by offset: the hash of each stretch chains over the one before's stated hash
        let mut earlier: BTreeMap<u64, ContentHash> = self
            .closes(i)?
            .into_iter()
            .filter(|(at, _)| *at < end)
            .map(|(at, c)| (at, c.hash))
            .collect();
        let mut stretches_hold = true;
        let mut pos = 0u64;
        // the close record before the stretch walked and the hash it states: an append head names them
        let mut last_close: Option<(u64, ContentHash)> = None;
        // where each list of the final index is: its blocks read whole and checked once, its entries read later
        let mut lists: Vec<(u64, u32, u64)> = Vec::new();
        let mut stated = stretches::StretchCheck::new();
        // a final index of a later kind: the blocks walked are taken as listed
        let unlisted = fin.final_unknown.is_some();
        let read = if unlisted {
            Ok(())
        } else {
            self.for_final(p, |ix| {
                let block = p.start.saturating_add(ix.self_offset());
                for list in ix.lists() {
                    stated.list(ix, &list);
                    if lists.len() <= verify::VERIFY_LISTS_MAX {
                        let (from, _) = ix.list_range(&list);
                        lists.push((
                            block.saturating_add(wide(from)),
                            list.count,
                            wide(ix.entry_len()),
                        ));
                    }
                }
            })
        };
        let not = verify::Verified::default();
        match read {
            Ok(()) if lists.len() <= verify::VERIFY_LISTS_MAX => {}
            Ok(()) | Err(ReadError::Index(_) | ReadError::Block { .. }) => return Ok(not),
            Err(e) => return Err(e),
        }
        let fits = |e: &IndexEntry| {
            usize::try_from(e.len).is_ok_and(|len| in_piece::<S::Error>(p, e.offset, len).is_ok())
        };
        let mut listed = verify::Lists::new(|at, b: &mut [u8]| self.src.read_at(at, b), fits);
        for (at, count, step) in lists {
            listed.add(at, count, step);
        }
        let head = self.head_of(p)?;
        let starts = head.head.as_ref().map_or(&[][..], |(_, t)| &t[..]);
        // below Integrity::Full the hashes are absent: the structure is checked, no hash
        let hashed = head.integrity() == Integrity::Full;
        stated.joined();
        let mut replay = verify::Replay::new(starts, listed, stated, end, !hashed);
        if unlisted {
            replay = replay.unlisted();
        }
        let mut h = blake3::Hasher::new();
        // a walk that spent its budget before the close stops short: what it hashed is not the piece
        let walked = walk_piece(
            0,
            end,
            |at, buf| {
                let off = in_piece(p, at, buf.len())?;
                self.src.read_at(off, buf).map_err(ReadError::Source)
            },
            |step| {
                // a close record before the last ends a stretch: its hash checks the stretch, the next chains over it
                if let Some((&at, _)) = earlier.first_key_value()
                    && at <= pos
                    && let Some((_, stated)) = earlier.pop_first()
                {
                    stretches_hold &=
                        at == pos && (!hashed || *h.finalize().as_bytes() == stated.0);
                    h = crate::piece::chained(&stated);
                    last_close = Some((at, stated));
                }
                match step {
                    Walked::Block(block) => {
                        // an append head goes on from the close before it, right after that close's tail
                        // the kind byte first: only an append head is read again
                        let head = block.get(5) == Some(&BlockKind::AppendHead.to_u8());
                        if let Some(b) = head.then(|| Block::read(block).ok()).flatten() {
                            let tail_at = pos.checked_sub(wide(TAIL_LEN));
                            stretches_hold &= AppendHead::read(&b).is_ok_and(|a| {
                                last_close.is_some_and(|(at, hash)| {
                                    tail_at.is_some_and(|t| a.follows(at, t, &hash))
                                })
                            });
                        }
                        pos = pos.saturating_add(wide(block.len()));
                        let chunk = if hashed {
                            crate::piece::hash_block(&mut h, block, None)
                                .map(|(c, payload)| (c, Some(payload)))
                        } else {
                            Block::read_trusted(block)
                                .ok()
                                .and_then(|b| b.chunk())
                                .map(|c| (c, None))
                        };
                        replay.block(block, chunk.as_ref());
                    }
                    Walked::Raw(raw) => {
                        pos = pos.saturating_add(wide(raw.len()));
                        if hashed {
                            h.update(raw);
                        }
                        replay.raw(raw.len());
                    }
                }
            },
        )?;
        if let Some(e) = replay.listed().take_error() {
            return Err(ReadError::Source(e));
        }
        if let Some((offset, track_id, relation)) = replay.order() {
            return Err(ReadError::RelationOrder {
                offset: p.start.saturating_add(offset),
                track_id,
                relation,
            });
        }
        if let Some((offset, track_id)) = replay.grid_mark() {
            return Err(ReadError::GridStart {
                offset: p.start.saturating_add(offset),
                track_id,
            });
        }
        Ok(verify::Verified {
            holds: stretches_hold
                && walked
                && (!hashed || *h.finalize().as_bytes() == fin.hash.0)
                && replay.check(rows),
            steps: replay.steps(),
            held: replay
                .listed()
                .held()
                .saturating_add(replay.group_max())
                .saturating_add(replay.stretches_held()),
        })
    }

    /// The hash of the whole chunks of track `track_id` owned by `owner` that hold an item in `items`, folded from
    /// `from` ([TrackHash::then]) over the pieces in order. Folded from [TrackHash::START], it doesn't depend on where
    /// the chunks lie: the same chunks in other pieces or files give the same hash. Each chunk's unit hash comes from
    /// its index entry, so no payload is read; a chunk whose entry holds none, and every chunk of a piece whose index
    /// doesn't read, is read and hashed instead; a chunk read by its entry must be the one the entry names
    /// ([IndexError::BadEntries] else). A piece's head and close rows tell which track number is that
    /// track; with none for the track there, any number another owner's row doesn't name. Records are not chunks: a
    /// track's records are left out.
    ///
    /// Each chunk folded starts at or after the end of the one before ([ReadError::Overlap] else); a copy of the chunk
    /// before (the same items and unit hash) takes its place, so a block written again folds once. A piece read
    /// without its index is walked block by block: a damaged chunk of the track whose head still reads is an error,
    /// as on the index path, and bytes no block explains are counted in [RangeHash::skipped].
    pub fn range_hash(
        &self,
        track_id: TrackId,
        owner: OwnerId,
        items: Range<ItemNum>,
        from: TrackHash,
    ) -> R<RangeHash, S> {
        let mut fold = Fold::new(from);
        let end_of = |head: &ChunkHead| head.first_item.saturating_add(u64::from(head.count));
        let wanted = |head: &ChunkHead| head.first_item < items.end && end_of(head) > items.start;
        for i in 0..self.pieces.len() {
            let numbers = self.numbers_of(i, track_id, owner)?;
            let ours = |e: &IndexEntry| {
                e.kind.is_chunk()
                    && e.track().is_some_and(|t| numbers.takes(t))
                    && e.first_item < items.end
                    && e.end_item() > items.start
            };
            let p = self.piece(i)?;
            if self.head_of(p)?.head.is_none() {
                fold.out.headless = fold.out.headless.saturating_add(1);
            }
            let listed = self.track_entries(i, track_id);
            // a piece whose index is damaged is walked, whatever a lookup found without it: the walk tells its damage
            let by_index = self.index_loss(i)?.is_none();
            match listed {
                Ok(entries) if by_index => {
                    let mut buf = Vec::new();
                    // an entry of the track of a kind this reader doesn't fold: its bytes are counted, never dropped
                    for e in entries.iter().filter(|e| unfolded(e.kind)) {
                        fold.skip_bytes(u64::from(e.len));
                    }
                    for e in entries.iter().filter(|e| ours(e)) {
                        let offset = p.start.saturating_add(e.offset);
                        let (unit, read) = if e.unit.is_none() {
                            let b = self.read_block(i, e, &mut buf)?;
                            // the chunk the entry names with the range it states, or the index is damaged
                            let c = b
                                .chunk()
                                .filter(|c| {
                                    e.names_chunk(&c.head()) && range_of_columns(c, e.range)
                                })
                                .ok_or(ReadError::Index(IndexError::BadEntries))?;
                            let unit = TrackHash::chunk_unit(&c, &payload_hash(c.payload()));
                            (unit, UnitFrom::read(&b))
                        } else {
                            (e.unit, UnitFrom::Index)
                        };
                        fold.push(unit, e.first_item, e.end_item(), offset, read)?;
                    }
                }
                Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
                Ok(_) | Err(_) => {
                    let end = p.close_offset.unwrap_or(p.end.saturating_sub(p.start));
                    let mut at = p.start;
                    let mut failed = Ok(());
                    walk_piece(
                        0,
                        end,
                        |off, buf| {
                            let off = in_piece(p, off, buf.len())?;
                            self.src.read_at(off, buf).map_err(ReadError::Source)
                        },
                        |step| {
                            let offset = at;
                            let (bytes, whole) = match step {
                                Walked::Block(b) => (b, true),
                                Walked::Raw(b) => (b, false),
                            };
                            at = at.saturating_add(wide(bytes.len()));
                            if failed.is_err() {
                                return;
                            }
                            if !whole {
                                // a damaged chunk of the track, its head good: lost, as reading it by an index is
                                match ChunkHead::read_head(bytes) {
                                    Ok(head)
                                        if head.track_id == track_id
                                            && numbers.takes(head.track_number)
                                            && wanted(&head) =>
                                    {
                                        failed = Err(ReadError::Block {
                                            offset,
                                            error: BlockError::BadCrc,
                                        });
                                    }
                                    _ => fold.skip(bytes.len()),
                                }
                                return;
                            }
                            let Some((c, from)) = self
                                .read_payload(bytes)
                                .ok()
                                .and_then(|b| Some((b.chunk()?, UnitFrom::read(&b))))
                            else {
                                return;
                            };
                            let head = c.head();
                            if head.track_id == track_id
                                && numbers.takes(head.track_number)
                                && wanted(&head)
                            {
                                let unit = TrackHash::chunk_unit(&c, &payload_hash(c.payload()));
                                failed =
                                    fold.push(unit, head.first_item, end_of(&head), offset, from);
                            }
                        },
                    )?;
                    failed?;
                }
            }
        }
        Ok(fold.finish())
    }

    /// The track numbers piece `i`'s head and close rows give track `track_id` of `owner`, and those they give it
    /// for other owners.
    fn numbers_of(&self, i: usize, track_id: TrackId, owner: OwnerId) -> R<Numbers, S> {
        let p = self.piece(i)?;
        let rows = self
            .head_of(p)?
            .head
            .iter()
            .flat_map(|(_, t)| t.iter().map(|t| (t.track_id, t.owner, t.track_number)))
            .chain(
                p.close
                    .iter()
                    .flat_map(|(_, t)| t.iter().map(|t| (t.track_id, t.owner, t.track_number))),
            )
            .filter(|(id, ..)| *id == track_id);
        let mut n = Numbers::default();
        for (_, o, number) in rows {
            if o == owner {
                n.own.push(number);
            } else {
                n.others.push(number);
            }
        }
        Ok(n)
    }
}

/// The track numbers of one track in a piece, from its rows: its own, and those of the same id with other owners.
#[derive(Default)]
struct Numbers {
    own: Vec<TrackNum>,
    others: Vec<TrackNum>,
}

impl Numbers {
    /// Whether a chunk numbered `number` is the track's.
    fn takes(&self, number: TrackNum) -> bool {
        if self.own.is_empty() {
            !self.others.contains(&number)
        } else {
            self.own.contains(&number)
        }
    }
}

impl RangeHash {
    /// Take in a chunk of unit hash `unit` holding items `first..end`, read from the chunk if `read`.
    fn fold(&mut self, unit: &UnitHash, first: ItemNum, end: ItemNum, from: UnitFrom) {
        self.hash = self.hash.then(unit);
        let (start, stop) = (self.items.start, self.items.end);
        self.items = if self.chunks == 0 {
            first..end
        } else {
            start.min(first)..stop.max(end)
        };
        self.chunks = self.chunks.saturating_add(1);
        self.read = self.read.saturating_add(u64::from(from != UnitFrom::Index));
        self.unprotected = self
            .unprotected
            .saturating_add(u64::from(from == UnitFrom::Unprotected));
    }
}

/// Where [TapeReader::range_hash] took a chunk's unit hash from.
#[derive(Copy, Clone, PartialEq, Eq)]
enum UnitFrom {
    /// The chunk's index entry
    Index,
    /// The chunk's bytes, CRC-checked as read
    Bytes,
    /// The chunk's bytes, no CRC over its payload ([crate::Checked::Unprotected])
    Unprotected,
}

impl UnitFrom {
    /// Hashed from the bytes of the block `b`.
    fn read(b: &Block<'_>) -> Self {
        match b.checked() {
            crate::Checked::Unprotected => Self::Unprotected,
            _ => Self::Bytes,
        }
    }
}

/// A chunk [TapeReader::range_hash] holds back: a copy of it may follow.
#[derive(Copy, Clone)]
struct Held {
    unit: UnitHash,
    first: ItemNum,
    end: ItemNum,
    from: UnitFrom,
}

/// [TapeReader::range_hash]'s fold, one chunk behind: a copy of the chunk before (the same items and unit hash) takes
/// its place.
struct Fold {
    out: RangeHash,
    held: Option<Held>,
}

impl Fold {
    fn new(from: TrackHash) -> Self {
        Self {
            out: RangeHash {
                hash: from,
                items: ItemNum::ZERO..ItemNum::ZERO,
                chunks: 0,
                read: 0,
                unprotected: 0,
                skipped: 0,
                headless: 0,
            },
            held: None,
        }
    }

    /// Take in the chunk at `offset` of unit hash `unit` holding items `first..end`, taken as `from` says.
    fn push<E>(
        &mut self,
        unit: UnitHash,
        first: ItemNum,
        end: ItemNum,
        offset: u64,
        from: UnitFrom,
    ) -> Result<(), ReadError<E>> {
        let next = Held {
            unit,
            first,
            end,
            from,
        };
        match self.held {
            // a copy: the same items and the same unit hash; other bytes stating the same items overlap
            Some(h) if h.first == first && h.end == end && h.unit == unit => {}
            Some(h) if first < h.end => {
                return Err(ReadError::Overlap {
                    offset,
                    end: h.end.get(),
                });
            }
            Some(h) => self.out.fold(&h.unit, h.first, h.end, h.from),
            None => {}
        }
        self.held = Some(next);
        Ok(())
    }

    /// Count `n` bytes a walk found no block in.
    fn skip(&mut self, n: usize) {
        self.skip_bytes(wide(n));
    }

    /// Count `n` bytes left out: of no block, or of a block of a kind not folded.
    fn skip_bytes(&mut self, n: u64) {
        self.out.skipped = self.out.skipped.saturating_add(n);
    }

    fn finish(mut self) -> RangeHash {
        if let Some(h) = self.held.take() {
            self.out.fold(&h.unit, h.first, h.end, h.from);
        }
        self.out
    }
}

/// What [TapeReader::range_hash] folded.
///
/// The index path trusts the writer's statement: a chunk folded by its index entry ([Self::stated]) folds by the unit
/// hash its writer stated there, held by the index CRCs and never compared with the chunk's bytes. [Self::read]
/// chunks were hashed from their bytes. [TapeReader::verify] is what proves the stated hashes: it replays the piece
/// and compares each entry with its block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeHash {
    /// The track's hash after the chunks folded, from the hash given.
    pub hash: TrackHash,
    /// The items of the chunks folded: whole chunks, so from the first one's first item to the last one's end; empty
    /// when no chunk holds an item of the range.
    pub items: Range<ItemNum>,
    /// Chunks folded.
    pub chunks: u64,
    /// Chunks of those whose unit hash was read from the chunk, not the index: an entry made by a scan or by a writer
    /// below [Integrity::Full] ([IndexEntry::unhashed]), or a piece whose index doesn't read.
    pub read: u64,
    /// Chunks of those read whose payload no CRC covers ([crate::Checked::Unprotected], a piece of [Integrity::None]): the
    /// hash is of the bytes present, which nothing vouches for. A caller that needs vouched bytes refuses a hash
    /// with any.
    pub unprotected: u64,
    /// Bytes of pieces walked without their index that no block explains: damage that may have held chunks of the
    /// range whose heads are lost too; and bytes of blocks the track's index entries list of a kind this reader
    /// doesn't fold (a reserved kind). 0 when every byte walked is a block and every entry one folded.
    pub skipped: u64,
    /// Pieces whose head doesn't read (damaged, lost, of another layout): no head row states the track's number and
    /// owner, so their chunks are taken by the close rows, or with no close by the id alone: what the hash covers
    /// there no head vouched for. 0 when every piece's head read.
    pub headless: u64,
}

impl RangeHash {
    /// Chunks folded by the unit hash their index entry states, not read: the writer's statement, which
    /// [TapeReader::verify] proves.
    pub fn stated(&self) -> u64 {
        self.chunks.saturating_sub(self.read)
    }
}

/// Whether a track's entry of kind `kind` is one [TapeReader::range_hash] doesn't fold: not a chunk, records or a
/// summary (a reserved kind, or another kind's byte).
fn unfolded(kind: BlockKind) -> bool {
    !matches!(
        kind,
        BlockKind::Events
            | BlockKind::Series
            | BlockKind::Levels
            | BlockKind::Records
            | BlockKind::CodedRecords
            | BlockKind::KeyedPuts
            | BlockKind::Summary
            | BlockKind::TileSummary
    )
}

/// Whether `range`, an index entry's, holds for chunk `c`: none, or the range of one of its relation columns.
fn range_of_columns(c: &crate::Chunk<'_>, range: Option<(u64, u64)>) -> bool {
    let Some(range) = range else {
        return true;
    };
    c.columns()
        .filter(|col| col.kind == crate::ColumnKind::Relation)
        .any(|col| {
            crate::times::RelationColumn::open(c, col.param, |_| false)
                .ok()
                .flatten()
                .is_some_and(|values| values.range() == range)
        })
}

/// Where `n` bytes at `off` from the start of piece `p` begin in the source, when they lie within the piece.
fn in_piece<E>(p: &PieceInfo, off: u64, n: usize) -> Result<u64, ReadError<E>> {
    p.start
        .checked_add(off)
        .filter(|abs| abs.checked_add(wide(n)).is_some_and(|end| end <= p.end))
        .ok_or(ReadError::Index(IndexError::BadHead))
}

/// `entries` of piece `p` (from its index or a scan's checkpoints), when every block they name lies in the piece; an
/// index naming a block past it is damaged.
/// `entries` of piece `p` in file order, each block listed once (a block's state records excepted) and within the
/// piece: a block named twice would be read and folded twice.
/// Refuse entries `entries` of one track id in piece `p`, in file order, where a chunk's range starts below the top of
/// the range before it of its track number without a break marked.
fn ranges_in_order<E>(p: &PieceInfo, entries: &[IndexEntry]) -> Result<(), ReadError<E>> {
    let mut top: alloc::collections::BTreeMap<u32, u64> = alloc::collections::BTreeMap::new();
    for e in entries
        .iter()
        .filter(|e| e.kind == BlockKind::Events && !e.repeat)
    {
        if e.relation_break {
            top.remove(&e.number);
        }
        let Some((lo, hi)) = e.range else {
            continue;
        };
        if top.get(&e.number).is_some_and(|t| lo < *t) {
            return Err(ReadError::RelationOrder {
                offset: p.start.saturating_add(e.offset),
                track_id: e.track_id,
                relation: None,
            });
        }
        top.insert(e.number, hi);
    }
    Ok(())
}

/// What follows the stretch a scan reads.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum After {
    /// Nothing the reader knows: a run of blocks open there was torn.
    End,
    /// Blocks an index block lists: the piece goes on.
    Listed,
}

/// The piece at `start` of those a scan from `from` gave: one with nothing read past `from` when the first block
/// there is of another version.
fn first_of(start: u64, from: u64, scanned: Vec<PieceInfo>) -> PieceInfo {
    scanned
        .into_iter()
        .next()
        .filter(|p| p.start == start && p.version.is_none())
        .unwrap_or_else(|| {
            let mut unread = PieceInfo::new(start, Found::Scan { scanned: 0 });
            unread.end = from;
            unread
        })
}

/// Take what a scan of a stretch of the piece at `start` before its index block at `at` found into `piece` and
/// `entries`. The scan's entries of a block stand for those listed: they are all of it. Where the scan stopped, the
/// bytes up to the next block listed (else to `at`) are a gap: no index block covers them.
fn take_scanned(
    start: u64,
    at: u64,
    scanned: PieceInfo,
    piece: &mut PieceInfo,
    entries: &mut Vec<IndexEntry>,
) {
    let found = scanned.entries.unwrap_or_default();
    let offsets: BTreeSet<u64> = found.iter().map(|e| e.offset).collect();
    entries.retain(|e| !offsets.contains(&e.offset));
    piece.gaps.extend(scanned.gaps);
    piece.replaced.extend(scanned.replaced);
    piece.dropped_runs.extend(scanned.dropped_runs);
    piece.unknown_index = piece.unknown_index.or(scanned.unknown_index);
    let stopped = scanned.cut.unwrap_or(scanned.end);
    let next = entries
        .iter()
        .filter_map(|e| start.checked_add(e.offset))
        .filter(|next| *next >= stopped)
        .fold(at, u64::min);
    if stopped < next {
        piece.gaps.push((stopped, since(next, stopped)));
    }
    entries.extend(found);
    entries.sort_by_key(|e| e.offset);
}

/// The close record of `piece` and its offset when its close and tail, the tail ending at `end`, read whole and name
/// no next piece: a writer may write on after them.
fn closed_unlinked(piece: &PieceInfo, end: u64) -> Option<(&Close, u64)> {
    let (Some((close, _)), Some(close_at), Some(tail)) =
        (&piece.close, piece.close_offset, piece.tail)
    else {
        return None;
    };
    let whole = piece.close_error.is_none()
        && tail.ends(close, close_at)
        && close.next.is_none()
        && tail.piece_len == since(end, piece.start);
    whole.then_some((close, close_at))
}

fn in_order<E>(
    p: &PieceInfo,
    mut entries: Vec<IndexEntry>,
) -> Result<Vec<IndexEntry>, ReadError<E>> {
    // a block's state records by list, each list's in block order, whether a final index, checkpoints or a scan gave
    // them
    entries.sort_by_key(|e| (e.offset, e.list()));
    if !crate::index::in_file_order(&entries) {
        return Err(ReadError::Index(IndexError::BadEntries));
    }
    within_piece(p, entries)
}

fn within_piece<E>(
    p: &PieceInfo,
    entries: Vec<IndexEntry>,
) -> Result<Vec<IndexEntry>, ReadError<E>> {
    let fits = |e: &IndexEntry| {
        usize::try_from(e.len).is_ok_and(|len| in_piece::<E>(p, e.offset, len).is_ok())
    };
    if entries.iter().all(fits) {
        Ok(entries)
    } else {
        Err(ReadError::Index(IndexError::BadEntries))
    }
}

/// How much of `left` bytes fits one read into a `buf`-byte buffer; `left` may pass `usize::MAX` on 32-bit targets.
fn read_len(left: u64, buf: usize) -> usize {
    usize::try_from(left).map_or(buf, |left| left.min(buf))
}

/// Bytes a scan went from `from` to `to`, a place it reached going forward.
fn since(to: u64, from: u64) -> u64 {
    debug_assert!(to >= from, "a scan only goes forward");
    to.saturating_sub(from)
}

fn set_scanned(p: &mut PieceInfo, n: u64) {
    match &mut p.found {
        Found::Checkpoint { scanned } | Found::Scan { scanned } => *scanned = n,
        Found::Tail => {}
    }
}

/// The count of the samples entry `e` lists when they are on `grid`, of `period` ticks per sample: a chunk's u32, the
/// entry's first and last tick theirs on it; else None.
#[cfg(test)]
mod tests {
    use super::read_len;

    /// A piece without its entries keeps all else the scan of an unclosed piece found; its entries are not copied.
    #[test]
    fn a_piece_without_its_entries_keeps_the_rest() {
        use crate::sink::MemSink;
        use crate::tests::{distinct_tracks, records_on};
        use crate::{SyncPolicy, TapeWriter};

        let (defs, _) = distinct_tracks(3);
        let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        for k in 0..200 {
            let b = records_on(w.next_id(), &[1 + k % 3]);
            w.write_block(&defs, &b).unwrap();
        }
        let bytes = tape.to_vec().unwrap();
        let t = super::TapeReader::open(&bytes[..]).unwrap();
        let info = t.pieces().first().unwrap();
        assert!(
            info.entries.as_ref().is_some_and(|e| e.len() >= 200),
            "an unclosed piece is scanned"
        );
        let lean = info.without_entries();
        assert_eq!(lean.entries, None);
        let again = super::PieceInfo {
            entries: info.entries.clone(),
            ..lean
        };
        assert_eq!(&again, info, "all but the entries kept");
    }

    #[test]
    fn read_len_takes_the_buffer_past_4_gib() {
        assert_eq!(read_len((1 << 32) + 5, 4096), 4096);
        assert_eq!(read_len(1 << 32, usize::MAX), (1u64 << 32) as usize);
        assert_eq!(read_len(5, 4096), 5);
        assert_eq!(read_len(u64::MAX, 1 << 20), 1 << 20);
    }
}
