//! [TapeWriter::resume_on]: reopen an unclosed piece after a crash and go on writing it.
//!
//! The piece is found the way [TapeReader] finds it: by its tail, else from its newest checkpoint
//! with the stretch after it scanned up to the first block that isn't good, else scanned from its start. The bytes
//! kept are then walked from the start as a reader's [verify](crate::TapeReader::verify) walks them (the content-hash
//! walk: good blocks, and bytes no block explains), and the writer's state is rebuilt as the writer had it. A good
//! block is taken wherever the walk meets one; in bytes no block explains, a block the index lists is a damaged block
//! kept by its entry when it ends before the next good block, else those bytes are junk, placed and never listed:
//!
//! - every block is accounted as a write accounts it: the BLAKE3 content hash, the index entries and
//!   the track ranges, the state records it holds ([super::near]), the counts, the session and the next seq;
//! - a damaged block the index lists stands for what its entries say: a state record in it leaves its slot unknown
//!   to the writer, so the next put writes; a chunk goes into its track's hash by the unit hash of its entry, the
//!   records of a damaged block of data don't (its entry names no track): each track that may hold records (the
//!   piece defines or its head carries it, no series or state track) leaves them out of its hash and its close row
//!   is marked incomplete ([TrackRange::incomplete](crate::piece::TrackRange::incomplete)), as is the track of a
//!   damaged chunk whose entry holds no unit hash;
//! - junk may hold a record of any slot: no plain state item is known after it, none of a piece before is taken for
//!   it, and the next put or use writes whatever lies near. A torn end behind a pad and an index block a good one
//!   after it names hold none, and leave them known;
//! - a checkpoint index block moves the indexer on as placing it did; in an aligned piece a checkpoint due after a
//!   block waits for the next chunk, as it did.
//!
//! A piece whose last close and tail read whole is closed, not ended: the resume cuts off a torn append after the
//! tail, then writes on after the tail, an append head ([AppendHead]) first, every byte before it as it was. The
//! append head goes out with the first block written: closed again with nothing appended, the piece gets no byte. A good
//! block after the tail refuses ([ResumeError::GoodBlockAfterCut]), unless damage between them held the append head and
//! a block behind proves that the piece goes on there. A close naming a next piece (a cut) ends its piece
//! for good: the resume marks it closed ([TapeSink::close]) and returns [ResumeError::Continued]. Blocks after an
//! append head that names a whole close and tail, naming no next piece, are the piece going on: the resume keeps that
//! close and goes on after them.
//!
//! A sink that refuses to cut bytes in use ([TapeSink::refuses_cut], a file a reader maps on Windows) gets the piece
//! going on past the torn end, in the same session, when the layout the piece names has gaps: the bytes stay, FFh bytes
//! fill up to the next multiple of [Layout::resume_align](crate::Layout::resume_align), and a reader takes both for a
//! gap. The sink's error comes back instead, the bytes as they were, where a reader would not find the blocks after
//! them: past [Layout::gap_max](crate::Layout::gap_max), before a layout record is kept, right after a tail (an append
//! head follows its tail), and where the bytes hold chunks of a torn unit, which would be written twice.
//!
//! Else the piece is kept up to the end of its last good block, counted or not: the puts after the last counted block
//! stay. What ends a piece (the final index, a close without its tail) is dropped: the piece is open again, and so are
//! puts at the end that belong with a block after them ([FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT)): that call is given
//! again whole. When the last block kept is counted, the writer acts after it again (a checkpoint when due), as a
//! crash may have come before it did; a piece holding only its head gets the layout and the producer put after it,
//! and the next call given definitions puts those of the tracks the head carries first.
//!
//! Only a torn end is ever cut: whole blocks, then a record the bytes stop inside of, or blank (zero) bytes to the
//! end. A whole record in the bytes to cut that fails its check, bytes that start no record, or a whole tail that
//! didn't end its close is damage: the resume refuses ([ResumeError::Damaged]) and every byte stays. A whole-length
//! record that fails its check is torn only where the zeros that run from inside it to the end cross a 512-byte
//! sector boundary, wherever they start; a whole close record followed by a tail's length of bytes, not all zero, is
//! damage whatever they hold. A closed piece whose close record alone, or with bytes before it, is lost is gone on
//! behind: its tail says it was whole (`lost`). Rot that zeroes the end of a complete close across a boundary is cut as a crash is.
//!
//! An older end lost in the middle, of a piece written on and closed again or torn, is gone on past where the blocks
//! behind it prove that they are the piece's (`ends`): the last close and its tail, whole at the end of the bytes, else
//! an append head or an index block right behind the hole that states its own place. The bytes lost stay and are named
//! ([Resumed::lost_ends]); what they may have held stays unknown to the writer and to every later resume.
//!
//! A piece with a close in force (its close record and tail whole, naming no next piece) is never read before that
//! close. The writer's state there comes from the close record (each track's range, hash and counted records, the
//! session and the seq of its id), the piece head, the puts after the head (the layout and the producer to check), and,
//! for a piece holding chunks or bytes after the tail, the index chain and each track's last chunk (the newest
//! relation values; a chain that doesn't read leaves those tracks unread). The definitions before the close are known
//! from the index once a put needs them, and not written again while they lie near (`super::recall`). Only the close
//! record, its tail and the bytes after them are walked and replayed. Damage before the close never stops a writer going on.
//!
//! Since what the writer adds depends only on the blocks before it, the calls since and the [WriterOptions] (give the
//! ones it was written with), the same calls after the resume as after the last block kept give the bytes, and the
//! content hash, of a piece written without the crash. A put is idempotent: an application puts again what it uses
//! (a put whose item lies close behind writes nothing), so it needs no record of which puts made it. Blocks of data
//! are given again from [TapeWriter::next_id] on; a call that places several counted blocks (a chunk with deferred
//! blocks in its gap) is given again whole.
//!
//! The writer keeps no definitions: the application passes its own with each call after the resume, as before. The
//! layout and the producer of the [WriterOptions] are checked against those the piece names, before anything is cut
//! off or written: another one is refused ([InputError::Layout], [InputError::Producer]), as the writer would place
//! blocks the way the file says it doesn't. A piece whose layout or producer record didn't survive is checked
//! against nothing: the options say what it is.
//!
//! Every length and offset read back goes through [FromFile] and a cap ([crate::MAX_BLOCK_LEN]) or the piece's end;
//! the walk moves on at least one byte a step, so it ends within the piece's length.

mod ends;
mod lost;
mod pad;
mod relisted;

pub use ends::{LostEnd, MissingProof};
pub(crate) use pad::torn_and_padded;

use ends::{BadRun, EndHole, GoesOn, Proven, refused};
use lost::{LostClose, Which};

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::{InputError, ResumeError, TapeWriter, WriteError, WriterOptions};
use crate::index::{
    BlockCount, IndexBlock, IndexEntry, IndexError, IndexKind, STATE_TRACK_ID, is_structural,
};
use crate::piece::named::{EndMarks, NamedBlocks};
use crate::piece::rows::CloseRows;
use crate::piece::{
    AppendHead, Close, CloseBlock, CloseReason, PieceHeadBlock, PieceIdent, TAIL_LEN, Tail,
    TrackRange, TrackStart, Walked, hash_block, walk_piece,
};
use crate::reader::carry::Carry;
use crate::reader::{ByteSource, ReadError, TapeReader, wide};
use crate::sink::{TapeSink, sink_err};
use crate::state::{ItemHash, Slot};
use crate::{
    Block, BlockKind, CRC_LEN, FLAG_REPEAT, FromFile, HEADER_LEN, MAX_BLOCK_LEN, block_len,
};

/// Bytes the walk reads and hashes at once in a stretch that holds no block.
const JUNK_READ_MAX: usize = 1 << 20;

/// Take into `kept` the newest item before `before` of each plain state track of piece `i` of `reader`, the one placed
/// longest ago first. Gives the tracks whose newest record there doesn't read: an older item of one isn't in force.
/// `idents` and `bytes_max` as [read_keys] takes them.
pub(crate) fn read_states<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    idents: &BTreeMap<crate::TrackNum, crate::index::TrackIdent>,
    before: u64,
    bytes_max: usize,
    kept: &mut super::kept::Kept,
) -> Result<Vec<crate::TrackNum>, ReadError<B::Error>> {
    let mut unread = Vec::new();
    let mut items = Vec::new();
    for (track, item) in reader.states_in(i, before)? {
        match item {
            Some(item) => items.push((track, item)),
            None => unread.push(track),
        }
    }
    items.sort_by_key(|(_, s)| s.offset);
    for (track, s) in items {
        if let Some(ident) = idents.get(&track) {
            kept.placed(track, *ident, s.at, &s.item, bytes_max);
        }
    }
    Ok(unread)
}

/// Take into `kept` the live keys of each keyed state track of piece `i` of `reader` in force at `before`: the
/// tracks with keyed records in the piece and those whose head row `rows` marks [TrackStart::keys_carried]. A
/// track's keys are complete when every record read and the piece carries the keys in force at its start
/// ([KeysAt::is_whole](crate::reader::KeysAt::is_whole)). When every record read but the piece doesn't carry them
/// ([KeysAt::not_carried](crate::reader::KeysAt::not_carried)), they are the records the piece wrote after its carry,
/// deletions too, incomplete: the keys of the piece before go under them ([super::kept::Kept::keys_after]), and the
/// records its carry holds are kept apart to be compared with those ([super::kept::Kept::key_carried]). Else they are
/// doubted. `idents` gives the
/// track each number stands for; a track it doesn't name is passed over. The keys count under `bytes_max`, the plain
/// items of `kept` forgotten first.
pub(crate) fn read_keys<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    rows: &[TrackStart],
    idents: &BTreeMap<crate::TrackNum, crate::index::TrackIdent>,
    before: u64,
    bytes_max: usize,
    kept: &mut super::kept::Kept,
) -> Result<(), ReadError<B::Error>> {
    let mut tracks = reader.keyed_tracks_in(i)?;
    tracks.extend(
        rows.iter()
            .filter(|r| r.keys_carried)
            .map(|r| r.track_number),
    );
    let mut carry = reader.carry(i)?;
    for n in tracks {
        if let Some(ident) = idents.get(&n).copied() {
            read_track_keys(&mut carry, (n, ident), before, bytes_max, true, kept)?;
        }
    }
    Ok(())
}

/// [read_keys] of keyed state track `n` alone, in the piece of `carry`. Unless `trusted`, the piece counts as one that
/// doesn't carry its keys, whatever its head says.
fn read_track_keys<B: ByteSource>(
    carry: &mut Carry<'_, B>,
    (n, ident): (crate::TrackNum, crate::index::TrackIdent),
    before: u64,
    bytes_max: usize,
    trusted: bool,
    kept: &mut super::kept::Kept,
) -> Result<(), ReadError<B::Error>> {
    let (keys, deleted) = carry.reader().keys_with_deletions(carry, n, b"", before)?;
    let read = keys.lost.is_empty() && keys.uncovered.is_empty() && !keys.spent;
    let whole = read && trusted && !keys.not_carried;
    let mut items: Vec<_> = keys.items.values().collect();
    if read && !whole {
        // the piece's own records over the keys of the pieces before; a record in its carry may be stale, but a
        // deletion there is the piece's own: a cut carries none
        let carry_end = carry.end()?;
        for s in items.extract_if(.., |s| s.offset < carry_end) {
            kept.key_carried(n, ident, s.at, &s.item);
        }
        items.extend(&deleted);
    }
    items.sort_by_key(|s| s.offset);
    for s in items {
        kept.key_placed(n, ident, s.at, &s.item, whole, bytes_max);
    }
    if read {
        kept.keys_known(n, ident, whole);
    } else {
        // the live keys alone: the piece's deletions of older keys aren't among them, so older keys never make
        // these complete
        kept.keys_doubted(n, ident);
    }
    Ok(())
}

/// Check the keys `kept` of piece `i` of `reader`, in force at `before`, against `older`, the keys of the pieces before
/// it. A writer up to 0.35.0 could carry a stale record of a key and mark the track's row
/// [TrackStart::keys_carried]: a record in the piece's carry that is older than the one the piece before holds. Such a
/// track is read again as one the piece doesn't carry, so that the keys of the pieces before go under its own records.
/// A sound piece costs no read, unless a key was put again at an earlier time.
pub(crate) fn distrust_stale<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    before: u64,
    bytes_max: usize,
    kept: &mut super::kept::Kept,
    older: &super::kept::Kept,
) -> Result<(), ReadError<B::Error>> {
    let mut behind: BTreeMap<_, alloc::collections::BTreeSet<Vec<u8>>> = BTreeMap::new();
    for (n, ident, key) in kept.keys_behind(older) {
        behind.entry((n, ident)).or_default().insert(key.to_vec());
    }
    if behind.is_empty() {
        return Ok(());
    }
    let mut carry = reader.carry(i)?;
    let carry_end = carry.end()?;
    for ((n, ident), keys) in behind {
        let (found, _) = reader.keys_with_deletions(&mut carry, n, b"", before)?;
        let stale = |k: &Vec<u8>| found.items.get(k).is_some_and(|s| s.offset < carry_end);
        if keys.iter().any(stale) {
            let mut own = super::kept::Kept::default();
            read_track_keys(&mut carry, (n, ident), before, bytes_max, false, &mut own)?;
            kept.replace_keys(n, own);
        }
    }
    Ok(())
}

/// Bytes past where the reader stopped that a resume looks through for a good block before it cuts them off.
///
/// A torn block is at most [MAX_BLOCK_LEN] long, and a block flushed before it lies right after it: twice that.
pub const RESUME_LOOK_MAX: u64 = 128 << 20;
/// Places past where the reader stopped that a resume reads whole as a block of the piece's sessions, at most.
pub const RESUME_PROBES_MAX: usize = 4;
/// Blocks after the piece head that a resume of a closed piece reads for the layout and the producer, at most: the
/// writer puts them right after the head.
const HEAD_PUTS_MAX: usize = 4;

/// What [TapeWriter::resume_on] kept of a piece.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resumed {
    /// Bytes of the piece kept: up to the end of its last good block, without the end of a piece.
    pub kept_bytes: u64,
    /// Bytes dropped after them: the end of a piece (final index, close, tail), and whatever the reader didn't take
    /// (a cut block, damage, stale data).
    pub dropped_bytes: u64,
    /// Where the writer goes on when the sink refused to cut the bytes dropped ([TapeSink::refuses_cut]): they stay in
    /// the piece as a gap, padded up to this place, a multiple of [Layout::resume_align](crate::Layout::resume_align).
    /// The blocks of puts of [Self::dropped_run] then stay too, listed as any put read before a gap, those of a group
    /// not. None when the bytes were cut, or there were none.
    pub padded_to: Option<u64>,
    /// Where the reader stopped taking blocks before the end of the bytes ([crate::PieceInfo::cut]).
    pub cut: Option<u64>,
    /// The kept blocks the index lists, in file order, offsets from the piece's start: what the final index will
    /// list of them. Of a closed piece, those after its last close.
    pub entries: Vec<IndexEntry>,
    /// The state of a close record found without a whole tail after it (a crash in the end of the piece): the piece
    /// was being ended, and is open again.
    pub ended: Option<CloseReason>,
    /// The run of blocks belonging with a block after them ([FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT)) that the resume
    /// dropped at the end of what it kept, from [Self::kept_bytes] on: a group of puts
    /// ([TapeWriter::put_group](super::TapeWriter::put_group)) or a unit of chunks a crash tore, or puts whose block
    /// of data never came. None when the kept bytes end in a whole run or none.
    pub dropped_run: Option<core::ops::Range<u64>>,
    /// The layout the piece names, which the options were checked against; None when no layout record was kept.
    pub layout: Option<crate::Layout>,
    /// The last close record kept: the writer writes on after it. A closed piece is written on after its close and
    /// tail, with an append head first; a piece with blocks after its last close (a writer stopped while writing on)
    /// goes on after them.
    pub after_close: Option<Close>,
    /// The bytes up to the tail of a piece closed whole whose close record, or more before it, doesn't read: the
    /// writer goes on behind that tail and leaves them. Blocks may have lain there: the items, definitions and keys
    /// in them are unknown to the writer, and [Self::entries] doesn't count their items. A caller that counts on from
    /// those entries all the same gives the numbers of lost items again, and places samples too early with no gap.
    /// Where the range holds the close record alone, no block was lost.
    pub lost_close: Option<core::ops::Range<u64>>,
    /// The stretches that held an older end of the piece and don't read, in file order: the piece was closed, written
    /// on and closed again or torn, and the resume went on past them ([LostEnd]). The bytes stay, the piece never
    /// verifies whole again, and what may have lain there is unknown to the writer, unless the blocks around say that
    /// it was the end alone. A resume that goes on from a whole last close holding the rows of every track reads
    /// nothing before it, and names none: ask [TapeReader::lost_stretches](crate::TapeReader::lost_stretches) or
    /// [TapeReader::verify](crate::TapeReader::verify).
    pub lost_ends: Vec<LostEnd>,
    /// The tracks whose next item number isn't known, since blocks of data were lost that may have held items of them:
    /// their next chunk is refused until the caller states its number ([TapeWriter::accept_next_item]). A track of
    /// records alone counts no items and may be among them; a track defined in the lost bytes alone isn't, and its
    /// chunks are refused too.
    pub items_unproven: Vec<crate::TrackNum>,
    /// Which number stands for which track and clock in the definitions the resume read: the walked blocks, and the
    /// puts after the head of a piece written on after its close. A chain's resume ([crate::PieceChain::resume_on])
    /// takes those of its pieces present first, the last one's up to its last close, also when it starts a new
    /// piece. An application numbers with them ([crate::Definitions::with_numbers]), so the tracks and clocks it
    /// defines again keep their numbers.
    pub numbers: crate::Numbers,
    /// Track and clock definitions a chain's resume could not read in the pieces before the resumed piece's own
    /// writes: blocks that don't read, items that don't decode, and one per piece whose lookup budget
    /// ([OpenOptions::state_read_max](crate::OpenOptions::state_read_max)) ran out. Not zero, some numbers may be
    /// missing from [Self::numbers], and a track or clock defined again may get a new one.
    pub numbers_unread: usize,
}

impl Resumed {
    /// A piece started anew, `bytes` long (its head and the puts after it).
    pub(crate) fn started(bytes: u64) -> Self {
        Self {
            kept_bytes: bytes,
            dropped_bytes: 0,
            padded_to: None,
            cut: None,
            entries: Vec::new(),
            ended: None,
            dropped_run: None,
            layout: None,
            after_close: None,
            lost_close: None,
            lost_ends: Vec::new(),
            items_unproven: Vec::new(),
            numbers: crate::Numbers::new(),
            numbers_unread: 0,
        }
    }
}

/// A [TapeSink] read as a [ByteSource].
pub(crate) struct SinkSource<'a, S>(pub(crate) &'a S);

impl<S: TapeSink> ByteSource for SinkSource<'_, S> {
    type Error = S::Error;

    fn size(&self) -> Result<u64, S::Error> {
        self.0.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), S::Error> {
        self.0.read_at(offset, buf)
    }

    /// The sink's first byte, counted from its base as its reads are.
    fn start(&self) -> Result<u64, S::Error> {
        Ok(self.0.front()?.saturating_sub(self.0.base()))
    }
}

/// One step of the walk: a block (good or not) or a stretch that holds none.
#[derive(Copy, Clone, Debug)]
struct Step {
    at: u64,
    len: u64,
    what: What,
}

#[derive(Copy, Clone, Debug)]
enum What {
    /// A block by its header or its index entries: its kind, header flags (0 when unreadable) and whether its first
    /// entry marks it a block of puts.
    Block {
        kind: BlockKind,
        flags: u16,
        entry_repeat: bool,
    },
    /// Bytes no header or entry explains: a gap, damage.
    Junk,
}

/// A step of the walk of the bytes kept: a good block, or bytes no block explains (those next to each other as one).
#[derive(Clone, Copy)]
struct Walk {
    at: u64,
    len: u64,
    good: bool,
}

impl Walk {
    fn end(&self) -> u64 {
        self.at.saturating_add(self.len)
    }
}

impl Step {
    /// The junk from `at` to `end` (empty when `end` is not past `at`).
    fn junk(at: u64, end: u64) -> Self {
        Self {
            at,
            len: end.saturating_sub(at),
            what: What::Junk,
        }
    }

    fn end(&self) -> u64 {
        // a step lies within the piece: at + len <= its end
        self.at.saturating_add(self.len)
    }

    /// A block the writer counts: not one of the file structure, not a block of puts or copies.
    fn counted(&self) -> bool {
        match self.what {
            What::Block {
                kind,
                flags,
                entry_repeat,
            } => {
                let repeat = flags & FLAG_REPEAT != 0 || entry_repeat;
                !is_structural(kind) && !repeat
            }
            What::Junk => false,
        }
    }
}

/// The piece's blocks as the reader knows them: index entries and gaps by offset, and where the piece ends.
struct Layout {
    /// The entries of each block by offset: one, or one per state record
    entries: BTreeMap<u64, Vec<IndexEntry>>,
    gaps: BTreeMap<u64, u64>,
    end: u64,
    /// The resume places of a layout with gaps ([Layout::resume_align](crate::Layout::resume_align)), else 0
    align: u64,
    /// Its longest gap ([Layout::gap_max](crate::Layout::gap_max))
    gap_max: u64,
    /// The ident its head states; None without one, or a head that doesn't read
    ident: Option<PieceIdent>,
    /// Where the last close starts, when it and its tail are whole and the walk starts before it: every block before it
    /// is the piece's
    whole_end: Option<u64>,
    /// The index of that close lists every block before it
    listed: bool,
    /// The holes behind which a block proves that the piece goes on
    proven: Vec<Proven>,
}

impl Layout {
    /// Take the bytes no reader took up to the end of a lost close that ends the piece in `src` ([LostClose]) as a gap.
    /// `closed` is where the close in force ends, if one reads.
    fn take_lost_end<S: TapeSink>(
        &mut self,
        src: &S,
        closed: Option<u64>,
    ) -> Result<(), WriteError<S::Error>> {
        let size = src
            .size()
            .map_err(sink_err("reading the length to resume"))?;
        let whole = closed == Some(self.end) && self.end == size;
        let Some(ident) = self.ident.filter(|_| !whole) else {
            return Ok(());
        };
        let Some(lost) = LostClose::at_end(src, self.end, size, ident)? else {
            return Ok(());
        };
        if lost.tail_at > self.end {
            self.gaps
                .insert(self.end, lost.tail_at.saturating_sub(self.end));
        }
        self.end = self.end.max(lost.known_end());
        Ok(())
    }

    /// The lost close whose tail `step`, an end of the piece whose close doesn't read whole, is: where the blocks
    /// stop, or an append head naming it follows. The bytes lost start at `from`.
    fn lost_at<S: TapeSink>(
        &self,
        src: &S,
        step: &Step,
        from: u64,
    ) -> Result<Option<LostClose>, WriteError<S::Error>> {
        let is_tail = matches!(
            step.what,
            What::Block {
                kind: BlockKind::Tail,
                ..
            }
        );
        let Some(ident) = self.ident.filter(|_| is_tail) else {
            return Ok(None);
        };
        let lost = LostClose::at_tail(src, from, step.at, self.end, ident)?;
        Ok(lost.filter(|l| l.appended || l.end() == self.end))
    }

    /// `step`, ended before the tail of a lost close when it holds one: bytes no block explains hide where they end.
    fn to_lost_tail<S: TapeSink>(&self, src: &S, step: Step) -> Result<Step, WriteError<S::Error>> {
        let Some(ident) = self.ident.filter(|_| matches!(step.what, What::Junk)) else {
            return Ok(step);
        };
        let range = step.at..step.end();
        let lost = LostClose::find(src, range, self.end, ident, Which::Appended)?;
        Ok(match lost {
            Some(l) if l.tail_at > step.at => Step::junk(step.at, l.tail_at),
            _ => step,
        })
    }

    /// Whether the tail of a lost close starts where `step`, bytes no block explains, ends.
    fn ends_lost<S: TapeSink>(&self, src: &S, step: &Step) -> Result<bool, WriteError<S::Error>> {
        if !matches!(step.what, What::Junk) || step.end() >= self.end {
            return Ok(false);
        }
        let next = self.step(src, step.end())?;
        Ok(self.lost_at(src, &next, step.at)?.is_some())
    }

    /// The step at `at` (before [Self::end]): a torn block, and bytes no block explains, end where a resume that
    /// could not cut them went on ([pad::went_on_in]).
    fn step<S: TapeSink>(&self, src: &S, at: u64) -> Result<Step, WriteError<S::Error>> {
        let step = self.step_stated(src, at)?;
        if self.align == 0 || self.gaps.contains_key(&at) || self.entries.contains_key(&at) {
            return Ok(step);
        }
        // a gap starts at the step or before it, so its end lies within the longest one from here
        let end = step
            .end()
            .min(at.saturating_add(self.gap_max).saturating_add(1));
        let Some(to) = pad::went_on_in(src, at, end, self.end, self.align)? else {
            return Ok(step);
        };
        if block_of(src, &step)?.is_some_and(|b| Block::read(&b).is_ok()) {
            return Ok(step);
        }
        Ok(Step {
            len: to.saturating_sub(at),
            ..step
        })
    }

    /// Whether a writer went on right after a pad at `step`, or at its end when no block explains it.
    fn went_on<S: TapeSink>(&self, src: &S, step: &Step) -> Result<bool, WriteError<S::Error>> {
        let at = match step.what {
            What::Junk => step.end(),
            What::Block { .. } => step.at,
        };
        Ok(self.align > 0 && at < self.end && pad::went_on_at(src, at, self.end, self.align)?)
    }

    /// The step at `at` as the index, the gaps or the header read from `src` state it.
    fn step_stated<S: TapeSink>(&self, src: &S, at: u64) -> Result<Step, WriteError<S::Error>> {
        let left = self.end.saturating_sub(at);
        if let Some(&len) = self.gaps.get(&at) {
            return Ok(Step {
                at,
                len: len.clamp(1, left),
                what: What::Junk,
            });
        }
        let mut header = [0u8; HEADER_LEN];
        let has_header = left >= wide(HEADER_LEN);
        if has_header {
            src.read_at(at, &mut header)
                .map_err(sink_err("reading back a block header"))?;
        }
        let flags = u16::from_le_bytes([header[6], header[7]]);
        if let Some(e) = self.entries.get(&at).and_then(|e| e.first()) {
            // an entry read from the file: a block's length at most, within the piece
            let len = FromFile::new(e.len)
                .at_most(MAX_BLOCK_LEN)
                .ok()
                .map(wide)
                .filter(|len| *len >= wide(HEADER_LEN + CRC_LEN) && *len <= left);
            if let Some(len) = len {
                let same = has_header && BlockKind::from_u8(header[5]) == e.kind;
                let flags = if same { flags } else { 0 };
                return Ok(Step {
                    at,
                    len,
                    what: What::Block {
                        kind: e.kind,
                        flags,
                        entry_repeat: e.repeat,
                    },
                });
            }
        }
        if has_header
            && let Ok(len) = block_len(&header)
            && wide(len) <= left
        {
            return Ok(Step {
                at,
                len: wide(len),
                what: What::Block {
                    kind: BlockKind::from_u8(header[5]),
                    flags,
                    entry_repeat: false,
                },
            });
        }
        // nothing reads here: up to the next block the index lists or the next gap
        let after = at.saturating_add(1);
        let to = [
            self.entries.range(after..).next().map(|(k, _)| *k),
            self.gaps.range(after..).next().map(|(k, _)| *k),
        ]
        .into_iter()
        .flatten()
        .fold(self.end, u64::min);
        Ok(Step {
            at,
            len: to.saturating_sub(at).max(1),
            what: What::Junk,
        })
    }
}

/// Where the kept part of a piece ends, from its steps up to the end of a piece: after the last of them that isn't a
/// block of puts belonging with the block after it ([FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT)): that call is given
/// again.
#[derive(Default)]
struct KeptEnd {
    /// End of the last step kept
    last: u64,
    /// Whether that step is a counted block
    counted: bool,
    /// The blocks marked [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT) after it: a run the block it belongs with never
    /// followed
    run: Option<core::ops::Range<u64>>,
    /// Whether [Self::run] holds a counted block: a torn unit of chunks
    run_counted: bool,
}

impl KeptEnd {
    fn take(&mut self, s: &Step) {
        if let What::Block { flags, .. } = s.what
            && flags & crate::FLAG_WITH_NEXT != 0
        {
            let start = self.run.as_ref().map_or(s.at, |r| r.start);
            self.run = Some(start..s.end());
            self.run_counted |= s.counted();
            return;
        }
        self.last = s.end();
        self.counted = s.counted();
        self.run = None;
        self.run_counted = false;
    }

    /// Where the piece in `sink` of `size` bytes goes on when the bytes after the kept ones stay ([pad::place_after]),
    /// `layout` the newest the kept blocks name. None when no reader would find it, or [Self::run] holds a counted
    /// block, which is given again.
    fn place_past<S: TapeSink>(
        &self,
        sink: &S,
        size: u64,
        layout: Option<crate::Layout>,
        options: &WriterOptions,
    ) -> Result<Option<u64>, WriteError<S::Error>> {
        if self.run_counted {
            return Ok(None);
        }
        // the puts of the run stay, the layout and the producer may be among them
        let mut stay = Named::default();
        stay.take_run(sink, self.run.clone().unwrap_or(self.last..self.last))?;
        stay.check(options)?;
        match stay.layout.or(layout) {
            Some(l) => pad::place_after(sink, self.last, size, &l),
            None => Ok(None),
        }
    }
}

/// The offset of a good block of one of `sessions` in the bytes of `src` from `from` to `size`, which a resume would
/// cut off: more than a torn end. It looks [RESUME_LOOK_MAX] bytes far and reads at most [RESUME_PROBES_MAX] places
/// whole, so crafted bytes cost a bounded read; where either runs out before the end of the bytes it can't tell they
/// hold no good block: [ResumeError::LookSpent]. With no session known (no block kept, a head the reader didn't
/// take), a good block of any session is the piece's.
fn good_block_after<S: TapeSink>(
    src: &S,
    from: u64,
    size: u64,
    sessions: &alloc::collections::BTreeSet<u32>,
) -> Result<Option<u64>, WriteError<S::Error>> {
    // the places looked at: a header starting before `end` is read whole, up to `size`
    let end = size.min(from.saturating_add(RESUME_LOOK_MAX));
    let mut probes = 0;
    let mut window = window_of(size.saturating_sub(from));
    let mut at = from;
    while at < end {
        // at most JUNK_READ_MAX, as min says
        let n = usize::try_from(
            size.min(end.saturating_add(wide(HEADER_LEN - 1)))
                .saturating_sub(at)
                .min(wide(JUNK_READ_MAX)),
        )
        .unwrap_or(JUNK_READ_MAX);
        let w = window.get_mut(..n).unwrap_or_default();
        src.read_at(at, w)
            .map_err(sink_err("reading back the bytes a resume cuts off"))?;
        // the places a whole header fits in this window, before `end`; the next window starts at the first that
        // doesn't
        let fits = n
            .saturating_sub(HEADER_LEN - 1)
            .min(usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX));
        for i in 0..fits {
            let Some(header) = w.get(i..i.saturating_add(HEADER_LEN)) else {
                break;
            };
            if header.get(..4) != Some(&crate::MAGIC[..]) {
                continue;
            }
            let Some(session) = crate::bytes::le_u32(header, 24) else {
                continue;
            };
            let Ok(len) = block_len(header) else { continue };
            let place = at.saturating_add(wide(i));
            let ours = sessions.is_empty() || sessions.contains(&session);
            if !ours || place.saturating_add(wide(len)) > size {
                continue;
            }
            if probes >= RESUME_PROBES_MAX {
                return Err(WriteError::Resume(ResumeError::LookSpent { offset: place }));
            }
            probes = probes.saturating_add(1);
            let mut block = vec![0u8; len];
            src.read_at(place, &mut block)
                .map_err(sink_err("reading back a block a resume cuts off"))?;
            if Block::read(&block).is_ok() {
                return Ok(Some(place));
            }
        }
        at = at.saturating_add(wide(fits.max(1)));
    }
    if end < size {
        return Err(WriteError::Resume(ResumeError::LookSpent { offset: end }));
    }
    Ok(None)
}

/// The unit a disk writes whole or not at all: a write a crash cut off leaves zeros from a boundary of it.
const SECTOR_LEN: u64 = 512;

/// Refuse a resume of the piece in `sink`, whose head doesn't read, as [TapeWriter::resume_on] refuses it, reading
/// only: a good block in its bytes ([ResumeError::GoodBlockAfterCut]) or bytes that aren't a torn end
/// ([ResumeError::Damaged]). Ok when the bytes are a head cut off by a crash, which a resume cuts away.
pub(crate) fn refuse_headless<S: TapeSink>(sink: &S) -> Result<(), WriteError<S::Error>> {
    let size = sink
        .size()
        .map_err(sink_err("reading the length to resume"))?;
    if let Some(offset) = good_block_after(sink, 0, size, &alloc::collections::BTreeSet::new())? {
        return Err(refused(offset, MissingProof::NoPlace));
    }
    match torn_end(sink, 0, size)? {
        Some(offset) => Err(WriteError::Resume(ResumeError::Damaged { offset })),
        None => Ok(()),
    }
}

/// Refuse a resume when a good block of any session lies between the end of the tail at `tail` and `size`.
fn no_good_block_after<S: TapeSink>(
    src: &S,
    tail: u64,
    size: u64,
    missing: MissingProof,
) -> Result<(), WriteError<S::Error>> {
    let none = alloc::collections::BTreeSet::new();
    let end = tail.saturating_add(wide(TAIL_LEN));
    match good_block_after(src, end, size, &none)? {
        Some(offset) => Err(refused(offset, missing)),
        None => Ok(()),
    }
}

/// Cut off the junk a crash left after the tail at `tail` of a piece the chain goes on from.
///
/// A good block or damage there refuses the resume instead.
fn cut_after_tail<S: TapeSink>(
    sink: &mut S,
    tail: u64,
    size: u64,
) -> Result<(), WriteError<S::Error>> {
    let end = tail.saturating_add(wide(TAIL_LEN));
    if size <= end {
        return Ok(());
    }
    no_good_block_after(sink, tail, size, MissingProof::NoDamage)?;
    if let Some(offset) = torn_end(sink, end, size)? {
        return Err(WriteError::Resume(ResumeError::Damaged { offset }));
    }
    sink.truncate(end)
        .map_err(sink_err("cutting the bytes after the tail"))
}

/// Where the bytes of `src` from `from` to `size`, which a resume would cut, hold damage rather than a torn end; None
/// when they are a torn end. A torn end is what a crash leaves of an append: whole blocks, then a record the bytes
/// stop inside of (fewer bytes than a header, a header naming more bytes than are left), or blank bytes (zeros) up to
/// the end, which a file holds where it grew but its data wasn't written. Damage is a whole record that fails its
/// check, bytes that don't start a record, or a whole tail: one that didn't end its close is not what a writer left.
///
/// A whole-length record that fails its check is torn only where the zeros that run from inside it to the end cross a
/// [SECTOR_LEN] boundary of the file before its end, as an unwritten stretch does, wherever in a sector they start:
/// zeros that start in its last sector are damage. A whole close
/// record followed by a tail's length of bytes or more, not all zero, is damage whatever they hold: a tail lies in one
/// sector, so a crash leaves it whole, short or blank. Each step moves on at least one byte, and reads at most
/// [MAX_BLOCK_LEN] or [JUNK_READ_MAX] bytes at once.
fn torn_end<S: TapeSink>(
    src: &S,
    from: u64,
    size: u64,
) -> Result<Option<u64>, WriteError<S::Error>> {
    let blank = blank_from(src, from, size)?;
    // where the zeros start that a cut-off write leaves: the first sector boundary of the file at or after `blank`
    let base = src.base();
    let unwritten = base
        .saturating_add(blank)
        .div_ceil(SECTOR_LEN)
        .saturating_mul(SECTOR_LEN)
        .saturating_sub(base)
        .min(size);
    let mut at = from;
    while at < blank && size.saturating_sub(at) >= wide(HEADER_LEN) {
        let mut header = [0u8; HEADER_LEN];
        src.read_at(at, &mut header)
            .map_err(sink_err("reading back a header a resume cuts off"))?;
        let Ok(len) = block_len(&header) else {
            // a header that runs into the blank end was being written
            return Ok((at.saturating_add(wide(HEADER_LEN)) <= blank).then_some(at));
        };
        let end = at.saturating_add(wide(len));
        if end > size {
            return Ok(rotted_length(src, at, size, &header, len)?.then_some(at));
        }
        let mut block = vec![0u8; len];
        src.read_at(at, &mut block)
            .map_err(sink_err("reading back a block a resume cuts off"))?;
        match Block::read(&block) {
            Ok(b) if b.kind == BlockKind::Tail => return Ok(Some(at)),
            // what follows a whole close record: its tail, which a crash leaves whole, short or blank
            Ok(b)
                if b.kind == BlockKind::Close
                    && size.saturating_sub(end) >= wide(TAIL_LEN)
                    && blank > end =>
            {
                return Ok(Some(end));
            }
            Ok(_) => at = end,
            // a record that runs into the zeros a cut-off write leaves was being written
            Err(_) => return Ok((end <= unwritten).then_some(at)),
        }
    }
    Ok(None)
}

/// Whether the record at `at` in `src`, whose `header` names `len` bytes, more than are left before `size`, is a whole
/// record whose length rotted rather than a torn one: its kind has a fixed length other than `len`, a block start lies
/// in its bytes, or its bytes up to `size` read as a good block once its header names their length. A torn record is
/// a prefix of one block and holds none of these.
fn rotted_length<S: TapeSink>(
    src: &S,
    at: u64,
    size: u64,
    header: &[u8; HEADER_LEN],
    len: usize,
) -> Result<bool, WriteError<S::Error>> {
    let fixed = match BlockKind::from_u8(header[5]) {
        BlockKind::Tail => Some(TAIL_LEN),
        BlockKind::AppendHead => Some(crate::piece::APPEND_HEAD_LEN),
        _ => None,
    };
    if fixed.is_some_and(|f| f != len) {
        return Ok(true);
    }
    // fewer bytes are left than `len`, at most MAX_BLOCK_LEN
    let left = usize::try_from(size.saturating_sub(at)).map_err(|_overflow| too_long(size))?;
    let mut bytes = vec![0u8; left];
    src.read_at(at, &mut bytes)
        .map_err(sink_err("reading back a torn record"))?;
    if bytes
        .get(1..)
        .is_some_and(|rest| rest.windows(crate::MAGIC.len()).any(|w| w == crate::MAGIC))
    {
        return Ok(true);
    }
    let Ok(stated) = u32::try_from(left) else {
        return Ok(false);
    };
    match bytes.get_mut(8..12) {
        Some(field) => field.copy_from_slice(&stated.to_le_bytes()),
        None => return Ok(false),
    }
    Ok(Block::read(&bytes).is_ok())
}

/// A buffer to read `len` bytes through, [JUNK_READ_MAX] of them at once at most.
fn window_of(len: u64) -> Vec<u8> {
    vec![0u8; usize::try_from(len).map_or(JUNK_READ_MAX, |n| n.min(JUNK_READ_MAX))]
}

/// Where the blank (zero) bytes that run to `size` start in `src`, not before `from`.
fn blank_from<S: TapeSink>(src: &S, from: u64, size: u64) -> Result<u64, WriteError<S::Error>> {
    let mut window = window_of(size.saturating_sub(from));
    let mut end = size;
    while end > from {
        // at most JUNK_READ_MAX, as min says
        let n = usize::try_from(end.saturating_sub(from).min(wide(JUNK_READ_MAX)))
            .unwrap_or(JUNK_READ_MAX);
        let start = end.saturating_sub(wide(n));
        let w = window.get_mut(..n).unwrap_or_default();
        src.read_at(start, w)
            .map_err(sink_err("reading back the end a resume cuts off"))?;
        if let Some(last) = w.iter().rposition(|b| *b != 0) {
            return Ok(start.saturating_add(wide(last)).saturating_add(1));
        }
        end = start;
    }
    Ok(from)
}

/// The offset of a block the reader took from `from` up to its end, after a block that ends the piece, which a resume
/// would cut off: a block of one of `sessions` (any with none known) that neither ends a piece itself nor is a put
/// belonging with a block after it ([crate::FLAG_WITH_NEXT]).
fn taken_after_end<S: TapeSink>(
    src: &S,
    layout: &Layout,
    from: u64,
    sessions: &alloc::collections::BTreeSet<u32>,
) -> Result<Option<u64>, WriteError<S::Error>> {
    let mut at = from;
    while at < layout.end {
        let step = layout.step(src, at)?;
        if let What::Block { flags, .. } = step.what
            && flags & crate::FLAG_WITH_NEXT == 0
            && !ends_piece(src, &step, true)?
        {
            let mut tag = [0u8; 4];
            src.read_at(step.at.saturating_add(24), &mut tag)
                .map_err(sink_err("reading back a block's session"))?;
            if sessions.is_empty() || sessions.contains(&u32::from_le_bytes(tag)) {
                return Ok(Some(step.at));
            }
        }
        at = step.end();
    }
    Ok(None)
}

/// Whether step `s` of the piece in `src` ends the piece: a close's summary block, a final index block, a close or a
/// tail. An index block of a kind this build doesn't know ends it inside an end already begun (`in_end`), as a later
/// writer's final index after its summary; elsewhere it is a block like any.
fn ends_piece<S: TapeSink>(src: &S, s: &Step, in_end: bool) -> Result<bool, WriteError<S::Error>> {
    let What::Block { kind, .. } = s.what else {
        return Ok(false);
    };
    match kind {
        BlockKind::Close | BlockKind::Tail | BlockKind::CloseSummary => Ok(true),
        BlockKind::Index => {
            // a step is at most MAX_BLOCK_LEN long
            let len = usize::try_from(s.len).map_err(|_overflow| too_long(s.len))?;
            let mut buf = vec![0u8; len];
            src.read_at(s.at, &mut buf)
                .map_err(sink_err("reading back an index block"))?;
            Ok(Block::read(&buf).is_ok_and(|b| match IndexBlock::read(&b) {
                Ok(ix) => ix.kind() == IndexKind::Final,
                Err(IndexError::UnknownKind(_)) => in_end,
                Err(_) => false,
            }))
        }
        _ => Ok(false),
    }
}

/// What a resume found of a piece before it rebuilds the writer: the blocks the index lists, the close in force it
/// goes on from, and the closes kept by offset.
struct Found<'a> {
    entries: &'a BTreeMap<u64, Vec<IndexEntry>>,
    base: Option<&'a Base>,
    closes: &'a BTreeMap<u64, (u64, Close)>,
    /// The newest close the walk met whose tail alone reads
    lost: Option<&'a LostClose>,
    /// The sessions of the blocks kept
    sessions: &'a alloc::collections::BTreeSet<u32>,
    /// The holes the walk went on past that held an older end
    holes: &'a [EndHole],
}

/// What a resume's replay reads besides the writer's state: the newest layout and producer the kept good blocks name,
/// and the piece's carry.
#[derive(Default)]
struct Named {
    layout: Option<crate::Layout>,
    producer: Option<String>,
    /// The slot, item hash and block of each of them
    read: BTreeMap<Slot, (ItemHash, Range<u64>)>,
    /// The numbers the track and clock definitions read give
    numbers: crate::Numbers,
    /// A block or bytes lie past the piece head
    past_head: bool,
    carry: CarryRun,
    /// The older ends lost
    lost_ends: Vec<LostEnd>,
}

impl Named {
    /// Refuse `options` that give another layout or producer than those named.
    fn check<E>(&self, options: &WriterOptions) -> Result<(), WriteError<E>> {
        if let Some(described) = self.layout
            && described != options.layout
        {
            return Err(WriteError::Input(InputError::Layout {
                described,
                given: options.layout,
            }));
        }
        if let Some(described) = &self.producer
            && *described != options.producer
        {
            return Err(WriteError::Input(InputError::Producer {
                described: described.clone(),
                given: options.producer.clone(),
            }));
        }
        Ok(())
    }

    /// Take those of the blocks in `run` of `src`, one after the other.
    fn take_run<S: TapeSink>(
        &mut self,
        src: &S,
        run: core::ops::Range<u64>,
    ) -> Result<(), WriteError<S::Error>> {
        let mut at = run.start;
        while let Some(step) = header_step(src, at, run.end)? {
            self.take(src, &step)?;
            at = step.end();
        }
        Ok(())
    }

    /// Take the layout and producer records of the good record block of `step` in `src`, and the numbers of its track
    /// and clock definitions.
    fn take<S: TapeSink>(&mut self, src: &S, step: &Step) -> Result<(), WriteError<S::Error>> {
        let What::Block {
            kind: BlockKind::Records | BlockKind::CodedRecords,
            ..
        } = step.what
        else {
            return Ok(());
        };
        // a block step is at most MAX_BLOCK_LEN long
        let len = usize::try_from(step.len).map_err(|_overflow| too_long(step.len))?;
        let mut buf = vec![0u8; len];
        src.read_at(step.at, &mut buf)
            .map_err(sink_err("reading back a block"))?;
        let Ok(b) = Block::read(&buf) else {
            return Ok(());
        };
        let mut body = Vec::new();
        let Ok(b) = b.decode(&mut body) else {
            return Ok(());
        };
        for r in b.records().flatten().filter(|r| r.track.is_definitions()) {
            let slot =
                match <crate::Describe<'_> as shrink_wrap::DeserializeShrinkWrap>::from_ww_bytes(
                    r.item,
                ) {
                    Ok(crate::Describe::Layout(l)) => {
                        self.layout = Some(l);
                        Slot::Layout
                    }
                    Ok(crate::Describe::Producer(p)) => {
                        self.producer = Some(p.name.to_owned());
                        Slot::Producer
                    }
                    Ok(crate::Describe::Track(t)) => {
                        self.numbers.take_track(t.number, t.id(), t.owner);
                        continue;
                    }
                    Ok(crate::Describe::Clock(c)) => {
                        self.numbers.take_clock(c.number, c.key, c.owner);
                        continue;
                    }
                    _ => continue,
                };
            self.read.insert(
                slot,
                (
                    ItemHash::of(r.item),
                    step.at..step.at.saturating_add(step.len),
                ),
            );
        }
        Ok(())
    }
}

/// What a resume's walk of the piece keeps: the blocks up to the cut, their sessions, the close records it writes on
/// after, and an end of a write session the walk met.
#[derive(Default)]
struct ResumeWalk {
    kept: KeptEnd,
    sessions: alloc::collections::BTreeSet<u32>,
    /// Close records kept, by offset: the content hash chains over each from there on.
    closes: BTreeMap<u64, (u64, Close)>,
    /// The steps that end a write session (final index, close record, tail) since the last other step.
    ending: Vec<Step>,
    /// Where an end that isn't whole, with a block after it, starts.
    ended_at: Option<u64>,
    /// The last close met whose tail alone reads
    lost: Option<LostClose>,
    /// Where the last bytes no block explains start, behind the last block kept
    junk: Option<u64>,
    /// The holes gone on past that held an older end
    holes: Vec<EndHole>,
    /// The one the walk is in
    open: Option<EndHole>,
    /// Why the walk went on past no more
    missing: Option<MissingProof>,
    /// The walk stopped at a block after an end that isn't the piece's going on
    stopped: bool,
}

impl ResumeWalk {
    /// Walk the steps from `at` to the end of `layout`, from the close in force `whole_base` of a closed piece.
    ///
    /// Returns `whole_base` when no step took it up.
    fn walk<S: TapeSink>(
        &mut self,
        sink: &S,
        layout: &mut Layout,
        mut at: u64,
        size: u64,
        mut whole_base: Option<WholeClose>,
    ) -> Result<Option<WholeClose>, WriteError<S::Error>> {
        while at < layout.end {
            let step = layout.to_lost_tail(sink, layout.step(sink, at)?)?;
            let step = layout.to_placed(sink, step, &self.sessions)?;
            at = step.end();
            self.note_hole(sink, layout, &step)?;
            let from = match step.what {
                What::Junk => *self.junk.get_or_insert(step.at),
                What::Block { .. } => self.junk.unwrap_or(step.at),
            };
            // an end whose close and tail read whole goes on with an append head naming them; anything else after it
            // is what a crash left there, ended below as the bytes are
            let whole = match whole_base.take() {
                Some(w) => Some(w),
                None => whole_close(sink, &self.ending)?,
            };
            if let Some((c, tail)) = whole {
                // the append after it may be lost up to the tail of the close that ended it
                if !appends_to(sink, &step, c.0, tail, &c.1)? && !layout.ends_lost(sink, &step)? {
                    match self.goes_on_past(sink, layout, &step, size, Some(&(c, tail)))? {
                        GoesOn::Yes => {}
                        GoesOn::Again => {
                            whole_base = self.ending.is_empty().then_some((c, tail));
                            at = step.at;
                            continue;
                        }
                        GoesOn::No => {
                            let missing = self.missing.unwrap_or(MissingProof::NoDamage);
                            no_good_block_after(sink, tail, size, missing)?;
                            self.stopped = true;
                            break;
                        }
                    }
                }
                self.ending.drain(..).for_each(|e| self.kept.take(&e));
                self.closes.insert(c.0, (tail, c.1));
            } else if ends_piece(sink, &step, !self.ending.is_empty())? {
                let lost = layout.lost_at(sink, &step, from)?;
                self.ending.push(step);
                if lost.is_some() && whole_close(sink, &self.ending)?.is_none() {
                    // the close that tail ends is lost, and the piece goes on behind it all the same
                    self.lost = lost;
                    self.junk = None;
                    self.ending.drain(..).for_each(|e| self.kept.take(&e));
                }
                continue;
            } else if !self.ending.is_empty() && layout.ends_lost(sink, &step)? {
                self.ending.push(step);
                continue;
            } else if !self.ending.is_empty() && layout.went_on(sink, &step)? {
                // a resume that could not cut an end a crash tore wrote on past it
                self.ending.drain(..).for_each(|e| self.kept.take(&e));
            } else if let Some(first) = self.ending.first() {
                let end = first.end();
                match self.goes_on_past(sink, layout, &step, size, None)? {
                    GoesOn::Yes => self.keep_ending(sink)?,
                    GoesOn::Again => {
                        at = step.at;
                        continue;
                    }
                    GoesOn::No => {
                        // an end that isn't whole with a block after it: a block after the end of the piece
                        self.ended_at = Some(end);
                        self.stopped = true;
                        break;
                    }
                }
            }
            if let What::Block { .. } = step.what {
                let mut tag = [0u8; 4];
                sink.read_at(step.at.saturating_add(24), &mut tag)
                    .map_err(sink_err("reading back a block's session"))?;
                self.sessions.insert(u32::from_le_bytes(tag));
                self.junk = None;
            }
            self.kept.take(&step);
        }
        Ok(whole_base)
    }
}

impl<S: TapeSink> TapeWriter<S> {
    /// Reopen the unclosed piece in `sink` (cut off by a crash, or cut in its end) to go on writing it, see the
    /// [module docs](self); a closed piece is written on after its last close. `options` are the ones it was written
    /// with. The piece is truncated to the end of its last counted block, and the writer acts after that block as it
    /// did; the caller then gives it the blocks from [Self::next_id] on, with the puts between them. Definitions in a
    /// damaged block are lost to the writer unless a later block holds them. The producer seq of
    /// [Self::adopt_block] starts again: the first block adopted shows no gap.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a writer's options are its own, as PieceChain::create_on takes them"
    )]
    pub fn resume_on(
        mut sink: S,
        options: WriterOptions,
    ) -> Result<(Self, Resumed), WriteError<S::Error>> {
        let size = sink
            .size()
            .map_err(sink_err("reading the length to resume"))?;
        let (mut layout, cut, base) = read_layout(&sink, &options)?;
        let mut walk = ResumeWalk::default();
        let mut at = 0;
        // a closed piece is walked from after its close in force, which is whole: the blocks before it stay unread
        let mut whole_base = None;
        if let Some(b) = &base {
            at = b.tail_at.saturating_add(wide(TAIL_LEN));
            walk.kept.last = at;
            walk.sessions.insert(b.id.session.get());
            whole_base = Some(((b.close_at, b.close), b.tail_at));
        }
        let whole_base = walk.walk_past(&sink, &mut layout, at, size, whole_base)?;
        // an end the bytes stop at, or only junk follows: kept when its close and tail are whole, the writer then
        // writes on after them; else dropped, the piece open again
        let mut write_on = false;
        if let Some(((offset, close), tail)) = whole_base {
            walk.closes.insert(offset, (tail, close));
            write_on = true;
        }
        if walk.ended_at.is_none() && !walk.ending.is_empty() {
            match whole_close(&sink, &walk.ending)? {
                Some(((offset, close), tail)) => {
                    if let Some(next) = close.next {
                        cut_after_tail(&mut sink, tail, size)?;
                        sink.close().map_err(sink_err("marking the piece closed"))?;
                        return Err(WriteError::Resume(ResumeError::Continued { next }));
                    }
                    walk.ending.drain(..).for_each(|e| walk.kept.take(&e));
                    walk.closes.insert(offset, (tail, close));
                    write_on = true;
                }
                None => walk.ended_at = walk.ending.first().map(Step::end),
            }
        }
        let ResumeWalk {
            kept,
            sessions,
            closes,
            ending,
            ended_at,
            lost,
            holes,
            missing,
            ..
        } = walk;
        let missing = missing.unwrap_or(MissingProof::NoDamage);
        // the reason of a close record dropped with the end it belongs to: the piece was being closed
        let ended = if write_on {
            None
        } else {
            close_in(&sink, &ending)?.map(|(_, c)| c.reason)
        };
        if let Some(from) = ended_at
            && let Some(offset) = taken_after_end(&sink, &layout, from, &sessions)?
        {
            return Err(refused(offset, missing));
        }
        if let Some(offset) = good_block_after(&sink, layout.end, size, &sessions)? {
            return Err(refused(offset, missing));
        }
        let kept_bytes = kept.last;
        // a proof in the torn end goes with it: a crash right after the cut would leave a piece no resume goes on with
        if let Some(hole) = layout.proven_in_cut(kept_bytes) {
            let offset = good_block_after(&sink, hole, size, &sessions)?.unwrap_or(hole);
            return Err(refused(offset, MissingProof::TornEnd));
        }
        if let Some(offset) = pad::torn_end_padded(&sink, kept_bytes, size, &options.layout)? {
            return Err(WriteError::Resume(ResumeError::Damaged { offset }));
        }
        let found = Found {
            entries: &layout.entries,
            base: base.as_ref(),
            closes: &closes,
            lost: lost.as_ref(),
            sessions: &sessions,
            holes: &holes,
        };
        let (mut w, mut named) = Self::rebuilt(sink, &options, &found, kept_bytes)?;
        let mut padded_to = None;
        if size > kept_bytes
            && let Err(error) = w.sink.truncate(kept_bytes)
        {
            // a layout with gaps lets the piece go on past bytes the sink can't cut
            let to = if S::refuses_cut(&error) && !write_on {
                kept.place_past(&w.sink, size, named.layout, &options)?
            } else {
                None
            };
            let Some(to) = to else {
                return Err(sink_err("truncating the piece to resume")(error));
            };
            let mut sink = w.sink;
            pad::fill(&mut sink, size, to)?;
            // the writer as a resume of the piece with the gap in it finds it
            (w, named) = Self::rebuilt(sink, &options, &found, to)?;
            padded_to = Some(to);
        }
        let entries = w.indexer.entries().to_vec();
        let after_close = closes.last_key_value().map(|(_, (_, c))| *c);
        // the copies of definitions written twice at once that the bytes stop before, as the writer would have
        // written them next
        w.write_copies()?;
        w.take_head_puts(named.past_head)?;
        // the definitions of the tracks the head carries follow the layout and the producer: lost with them, the next
        // call given definitions puts them
        w.carried_due =
            !named.past_head && w.head.as_ref().is_some_and(|(_, rows)| !rows.is_empty());
        // keys whose carry was lost with it are known only through the pieces before ([TapeWriter::keep_after])
        if w.carried_due {
            let rows: Vec<TrackStart> = w.head.iter().flat_map(|(_, r)| r).copied().collect();
            for r in rows.iter().filter(|r| r.keys_carried) {
                w.kept
                    .keys_known(r.track_number, (r.track_id, r.owner), false);
            }
        }
        if write_on {
            w.write_on()?;
        } else if let Some(l) = lost.filter(|l| kept_bytes == l.known_end()) {
            if !l.appended {
                w.write_on()?;
            }
            // a reader finds what follows the damage from an index block behind it alone
            w.place_link()?;
        } else if kept.counted {
            w.after_block()?;
        } else if w.head.is_some() {
            w.ensure_head()?;
        }
        // a piece of its head alone took the layout and the producer again: all it holds is its carry
        w.carried = named.carry.end_of(named.past_head, w.closed_bytes());
        w.head_run = named.carry.open;
        // the head's and the close's rows keep the numbers of tracks whose definitions the piece doesn't hold
        let mut numbers = crate::Numbers::new();
        for r in w.next_tracks(&w.indexer.track_ranges()) {
            numbers.take_track(r.track_number, r.track_id, r.owner.0);
        }
        numbers.take_all(&named.numbers);
        let resumed = Resumed {
            kept_bytes,
            dropped_bytes: size.saturating_sub(kept_bytes),
            padded_to,
            cut,
            entries,
            ended,
            dropped_run: kept.run.clone(),
            layout: named.layout,
            after_close,
            lost_close: lost.map(|l| l.from..l.tail_at),
            items_unproven: w.items_unproven(),
            lost_ends: named.lost_ends,
            numbers,
            numbers_unread: 0,
        };
        Ok((w, resumed))
    }

    /// A writer on `sink` as one that wrote the bytes up to `kept_bytes` of the piece `found` has it, its options
    /// checked against the layout and the producer they name; nothing is cut or written.
    fn rebuilt(
        sink: S,
        options: &WriterOptions,
        found: &Found<'_>,
        kept_bytes: u64,
    ) -> Result<(Self, Named), WriteError<S::Error>> {
        let (base, closes) = (found.base, found.closes);
        let mut w = Self::create_on(sink, options.sync);
        w.apply(options)?;
        // the content hash of the bytes kept and the steps of its walk, as a reader's verify takes them: good
        // blocks, and bytes no block explains
        if let Some(b) = base {
            w.take_base(b);
            // the blocks before the close aren't replayed: the keys and state items in force at it are read through
            // the index once a call needs them ([TapeWriter::load_keys])
            let (_, head_rows) = &b.head;
            let idents: BTreeMap<_, _> = head_rows
                .iter()
                .map(|r| (r.track_number, (r.track_id, r.owner)))
                .chain(
                    b.rows
                        .iter()
                        .map(|r| (r.track_number, (r.track_id, r.owner))),
                )
                .collect();
            w.keys_base = Some((b.close_at, idents, super::kept::Kept::default()));
        }
        let start = base.map_or(0, |b| b.close_at);
        let lost = (found.lost).filter(|l| closes.keys().all(|at| *at < l.close_at));
        let mut hash = blake3::Hasher::new();
        let mut walked: Vec<Walk> = Vec::new();
        let mut names = NamedBlocks::default();
        let mut marks = EndMarks::default();
        let mut pos = start;
        let tries = walk_piece(
            start,
            kept_bytes,
            |at, buf| w.sink.read_at(at, buf),
            |s| {
                if let Some((_, c)) = closes.get(&pos) {
                    hash = crate::piece::chained(&c.hash);
                }
                let (len, good) = match s {
                    Walked::Block(b) => {
                        hash_block(&mut hash, b, None);
                        // a block of a tape carried in an item, good in a hole, is none of the piece's
                        let is_own = !found.holes.iter().any(|h| h.hides(pos));
                        if is_own {
                            names.saw(pos, b);
                            marks.saw(pos, b);
                        }
                        (wide(b.len()), is_own)
                    }
                    Walked::Raw(r) => {
                        hash.update(r);
                        (wide(r.len()), false)
                    }
                };
                match walked.last_mut() {
                    Some(last) if !good && !last.good => last.len = last.len.saturating_add(len),
                    _ => walked.push(Walk { at: pos, len, good }),
                }
                pos = pos.saturating_add(len);
            },
        )
        .map_err(sink_err("reading back the piece to hash"))?;
        if !tries {
            return Err(WriteError::Resume(ResumeError::HashWalkSpent {
                end: kept_bytes,
            }));
        }
        if let Some(l) = lost {
            hash = hash_past_lost(&w.sink, l, kept_bytes)?;
        }
        // the final index block kept last, and where it ends
        let mut last_final = None;
        let mut buf = Vec::new();
        let mut named = match base {
            Some(_) => named_after_head(&w.sink, kept_bytes)?,
            None => Named::default(),
        };
        if let Some(b) = base {
            w.near_unread = Some(super::recall::Unread {
                close_at: b.close_at,
                head: named.read.clone(),
            });
            // blocks after the close are replayed over what lies before it
            if kept_bytes > b.tail_at.saturating_add(wide(TAIL_LEN)) {
                w.load_near();
            }
        }
        let mut past_head = base.is_some();
        // the last good block's count, a close whose append head alone names it, and whether a hole left blocks unknown
        let mut counted = None;
        let mut headed: Option<LostClose> = None;
        let mut unknown = false;
        // the carry: the head and the run of blocks after it that belong with the next; none after a close
        let mut carry = CarryRun {
            open: base.is_none(),
            end: 0,
        };
        for (i, s) in walked.iter().enumerate() {
            if s.good {
                let len = usize::try_from(s.len).map_err(|_overflow| too_long(s.len))?;
                buf.resize(len, 0);
                w.sink
                    .read_at(s.at, &mut buf)
                    .map_err(sink_err("reading back a block"))?;
                if lost
                    .is_some_and(|l| l.hides(s.at) && !l.is_own(&buf, w.next_seq, found.sessions))
                {
                    w.replay_junk(&Step::junk(s.at, s.end()), true, &mut buf)?;
                    continue;
                }
                let kind = BlockKind::from_u8(buf.get(5).copied().unwrap_or(0));
                if let Some(l) = lost.filter(|l| l.tail_at == s.at) {
                    let index = last_final.filter(|(_, end)| *end == l.close_at);
                    w.closed_by_lost(l, index.map(|(at, _)| at));
                }
                if let Some(l) = named_by_head(&buf, s.at)?
                    && !closes.contains_key(&l.close_at)
                    && lost.is_none_or(|lost| lost.close_at != l.close_at)
                {
                    let index = last_final.filter(|(_, end)| *end == l.close_at);
                    w.closed_by_lost(&l, index.map(|(at, _)| at));
                    headed = Some(l);
                }
                if is_final(&buf, s.at) {
                    last_final = Some((s.at, s.end()));
                }
                if let Some((tail, c)) = closes.get(&s.at) {
                    // a close kept read whole: its removed pieces go on in the next close
                    let b = Block::read(&buf).map_err(WriteError::Block)?;
                    let held = CloseBlock::read(&b).map_err(WriteError::Index)?;
                    w.closed_by(s.at, *tail, c, held.removed().collect());
                    w.rows_at_close(s.at, c, held.tracks());
                    if found.holes.iter().any(|h| h.range.end <= s.at) {
                        // its rows count what was lost before it too
                        w.restated(held.tracks());
                    }
                    if unknown {
                        w.indexer.list_all();
                    }
                }
                counted = Block::read(&buf).ok().map(|b| BlockCount::of(&b));
                w.replay_good(s.at, &buf)?;
                w.twice.saw(&buf);
                let step = Step {
                    at: s.at,
                    len: s.len,
                    what: What::Block {
                        kind,
                        flags: 0,
                        entry_repeat: false,
                    },
                };
                named.take(&w.sink, &step)?;
                past_head |= kind != BlockKind::PieceHead;
                carry.saw(kind, &buf, w.closed_past(s.end()));
                continue;
            }
            past_head = true;
            carry.open = false;
            w.twice.lost();
            let run = BadRun {
                at: s.at,
                end: s.end(),
                behind: walked.get(i.saturating_add(1)).filter(|n| n.good).copied(),
                counted,
            };
            let ends = (&names, &marks);
            if let Some((lost, listed)) =
                w.replay_run(found, ends, &run, (kept_bytes, &options.layout), &mut buf)?
            {
                named.lost_ends.push(lost);
                unknown |= !listed;
            }
        }
        // a group the replay leaves open is no group a reader takes whole
        w.groups_replayed();
        named.check(options)?;
        if let Some(l) = headed.filter(|l| {
            let before = |at: u64| at < l.close_at;
            closes.keys().all(|at| before(*at)) && lost.is_none_or(|lost| before(lost.close_at))
        }) {
            hash = hash_past_lost(&w.sink, &l, kept_bytes)?;
        }
        w.hash = hash;
        named.past_head = past_head;
        named.carry = carry;
        Ok((w, named))
    }

    /// Take the layout and the producer the piece holds: put when a block lies `past_head` (they follow the head
    /// first), so a use copies them as the writer before the crash did.
    fn take_head_puts(&mut self, past_head: bool) -> Result<(), WriteError<S::Error>> {
        self.head_put = past_head;
        if past_head {
            self.head_items = self.head_candidates()?;
        }
        Ok(())
    }

    /// Take the state of a closed piece at its close in force, before the close record: the piece head's tracks,
    /// the close's rows, the session and seq of the close record's id, the chunk count, the newest relation values
    /// and the newest series chunks.
    /// The definitions before the close are read once a put needs them ([super::recall]).
    fn take_base(&mut self, b: &Base) {
        let (head, tracks) = &b.head;
        self.session = b.id.session;
        // the close's seq is that of the last counted block, 0 before the first of a first piece
        self.next_seq = if b.id.seq == 0 && head.prev.is_none() && !b.counted {
            0
        } else {
            b.id.seq.wrapping_add(1)
        };
        self.set_level(head.integrity);
        self.indexer.start(tracks);
        self.indexer.seed_close(&b.rows);
        self.closed_rows = Some(b.known.clone());
        self.indexer.puts_before(b.puts.clone());
        self.head = Some((*head, tracks.clone()));
        // the close says whether its writer met bytes it couldn't read, which the writer here doesn't read again
        self.unlisted_from_head(head.unlisted_keys_unknown);
        if b.close.unlisted_keys_unknown {
            self.unlisted_doubted();
        }
        self.bytes = b.close_at;
        self.chunks = b
            .rows
            .iter()
            .fold(0u64, |n, r| n.saturating_add(u64::from(r.chunks)));
        self.relations.take_newest(&b.newest);
        self.grids = b.grids.clone();
    }

    fn replay_good(&mut self, at: u64, block: &[u8]) -> Result<(), WriteError<S::Error>> {
        let b = Block::read(block).map_err(WriteError::Block)?;
        let (Some(header), Some(crc)) = (
            block.first_chunk::<HEADER_LEN>(),
            block.last_chunk::<CRC_LEN>(),
        ) else {
            return Err(WriteError::Block(crate::BlockError::Short {
                needed: HEADER_LEN,
            }));
        };
        match b.kind {
            BlockKind::PieceHead if at == 0 => {
                if let Ok(h) = PieceHeadBlock::read(&b) {
                    let head = h.head();
                    self.session = b.session;
                    // the head carries the seq of the last counted block before it; a first piece starts at 0
                    self.next_seq = match head.prev {
                        Some(_) => b.seq.wrapping_add(1),
                        None => 0,
                    };
                    let tracks: Vec<_> = h.tracks().collect();
                    self.set_level(head.integrity);
                    self.indexer.start(&tracks);
                    self.head = Some((head, tracks));
                    self.unlisted_from_head(head.unlisted_keys_unknown);
                }
                self.account(block, header, *crc).map(drop)
            }
            BlockKind::Index => {
                let checkpoint = IndexBlock::read(&b)
                    .is_ok_and(|ix| ix.kind() == IndexKind::Checkpoint && ix.self_offset() == at);
                if checkpoint {
                    // moves the indexer on as placing it did; the bytes are the file's
                    self.indexer
                        .checkpoint(at, crate::BlockId::new(b.session, b.seq))
                        .map_err(WriteError::Index)?;
                    self.index_due = false;
                }
                self.account(block, header, *crc).map(drop)
            }
            _ => {
                let counted = !is_structural(b.kind) && !b.is_repeat();
                self.account(block, header, *crc)?;
                if counted && self.alignment() != 0 && self.checkpoint_due() {
                    self.index_due = true;
                }
                Ok(())
            }
        }
    }

    /// A block that doesn't read whole, which the index lists: its entries stand for it.
    fn replay_damaged(
        &mut self,
        entries: &[IndexEntry],
        e: IndexEntry,
        kind: BlockKind,
        bytes: &[u8],
    ) -> Result<(), WriteError<S::Error>> {
        let end = self.end_after(bytes.len())?;
        self.hash.update(bytes);
        self.indexer.placed_entries(entries, bytes.len());
        // a reader drops the group of puts the block may fall in: its records are not taken
        self.group_damaged();
        // its range relation's values go up to its range's top, as its writer saw them; its other values are unread
        for e in entries
            .iter()
            .filter(|e| e.kind == BlockKind::Events && !e.repeat)
        {
            if let Some(track) = e.track()
                && let Some(key) = self.indexer.key_of(track, Some(e.track_id))
            {
                self.relations
                    .seed_damaged(key, e.range.map(|(_, hi)| hi), e.relation_break);
            }
        }
        // a series chunk unread: its track's next chunk starts a grid
        for e in entries.iter().filter(|e| e.kind == BlockKind::Series) {
            self.grids.unread(e.track_id);
        }
        // a keyed record unread: its track's keys may miss it; of a track the writer doesn't know, every such track's.
        // A block naming only an unknown track's definition sets no doubt: the keyed records of that track are what
        // the keys may miss, and their own entries name them
        for e in entries.iter().filter_map(IndexEntry::state) {
            if let crate::state::Slot::Keyed { track, .. } = e.slot {
                self.doubt_keys(track);
            }
        }
        self.bytes = end;
        self.blocks = self.blocks.saturating_add(1);
        let data = match kind {
            BlockKind::Records | BlockKind::CodedRecords => e.track_id != STATE_TRACK_ID,
            BlockKind::Events | BlockKind::Series | BlockKind::Levels => true,
            _ => false,
        };
        if data && !e.repeat {
            self.holds_data = true;
        }
        if kind.is_chunk() {
            self.chunks = self.chunks.saturating_add(1);
            if !e.repeat
                && let Some(track) = e.track()
                && let Some(key) = self.indexer.key_of(track, Some(e.track_id))
            {
                self.relations.items_mut().count(key);
            }
            // into its track's hash by the unit hash the writer stated in its entry, as when it was placed; without
            // one the track's hash leaves it out and the close says so
            if !e.repeat {
                self.indexer.begin_block();
                if let Some(track) = e.track() {
                    if e.unit == crate::piece::UnitHash::NONE {
                        self.indexer.tally_unread(track, e.track_id);
                    } else {
                        self.indexer.tally_chunk(track, e.track_id, &e.unit);
                    }
                }
            }
        }
        // the records of a damaged block of data: its entry names no track, so each track that may hold records
        // leaves them out of its hash
        if matches!(kind, BlockKind::Records | BlockKind::CodedRecords)
            && !e.repeat
            && e.track_id != STATE_TRACK_ID
        {
            self.indexer.begin_block();
            let relations = &self.relations;
            self.indexer
                .tally_unread_records(|n| relations.takes_records(n));
        }
        // a state record in it: its slot's newest record is here, its item unknown
        for s in entries.iter().filter_map(IndexEntry::state) {
            self.near.wrote(
                s.slot,
                None,
                e.offset..e.offset.saturating_add(u64::from(e.len)),
                &self.near_policy,
            );
            if let crate::state::Slot::State { track } = s.slot {
                self.kept.forget(track);
                if let Some(key) = self.indexer.key_of(track, None) {
                    self.kept.lose(track, key);
                    self.indexer.state_placed(key, track);
                }
            }
        }
        Ok(())
    }

    /// Bytes no block or entry explains: hashed, placed, never listed. Where they are `damage`, neither a torn end a
    /// resume wrote on behind nor an index block, they may hold the newest record of any slot: no plain item is known until it is put again, and
    /// the next put or use of a definition or an item writes it whatever lies near.
    fn replay_junk(
        &mut self,
        step: &Step,
        damage: bool,
        buf: &mut Vec<u8>,
    ) -> Result<(), WriteError<S::Error>> {
        if step.at < step.end() {
            // bytes no block explains may hold keyed records of the tracks known so far, and the definitions and
            // keyed records of tracks the writer doesn't know
            let known: Vec<_> = self.indexer.known().collect();
            if damage {
                self.kept.lose_all(known.iter().copied());
                self.near.clear();
            }
            self.kept.all_keys_doubted(known);
            self.unlisted_doubted();
            self.group_damaged();
        }
        self.pass_over(step, buf)
    }

    /// The bytes of `step`, which no block explains, hashed and placed, never listed.
    fn pass_over(&mut self, step: &Step, buf: &mut Vec<u8>) -> Result<(), WriteError<S::Error>> {
        let mut at = step.at;
        let end = step.end();
        while at < end {
            let n = usize::try_from(end.saturating_sub(at))
                .map_or(JUNK_READ_MAX, |n| n.min(JUNK_READ_MAX));
            buf.resize(n, 0);
            self.sink
                .read_at(at, buf)
                .map_err(sink_err("reading back damaged bytes"))?;
            self.hash.update(buf);
            self.indexer.placed_unlisted(n);
            self.bytes = self.end_after(n)?;
            // n is at most end - at
            at = at.saturating_add(wide(n));
        }
        Ok(())
    }
}

/// The state of a closed piece at its close in force, read from that close record, its tail, the piece head, the
/// index chain and each track's last chunk: a resume goes on from there and replays only the bytes from the close
/// record on, never the blocks before it.
pub(crate) struct Base {
    /// Where the close record starts, and its tail.
    close_at: u64,
    tail_at: u64,
    close: Close,
    rows: Vec<TrackRange>,
    /// Those rows with the closes they go back to, for the next close
    known: CloseRows,
    head: (crate::piece::PieceHead, Vec<TrackStart>),
    /// The close record's id: the session, and the seq of the last counted block before it.
    id: crate::BlockId,
    /// Whether the index lists a counted block before the close (taken as so when the index doesn't read).
    counted: bool,
    newest: super::relations::Newest,
    /// The newest series chunks up to the close, for the grid start marks of the chunks after it
    grids: super::grids::Grids,
    /// The newest put of each state track's list before the close, of the entries listed: the final index after it
    /// goes on from them ([PagePuts](crate::PagePuts))
    puts: BTreeMap<crate::index::ListKey, crate::PutKey>,
}

/// What [read_layout] finds: the piece's blocks, where a scan was cut, and its state at its close in force.
type Read = (Layout, Option<u64>, Option<Base>);

/// The piece at the start of `sink` as a reader finds it: its blocks by index entry and gap, where it ends, where a
/// scan was cut, and its state at its close in force when that close and its tail are whole and name no next piece.
/// An index chain that doesn't read, its blocks not all found without it, leaves a closed piece's entries unknown
/// rather than refusing: damage before the close in force never stops a writer going on after it.
fn read_layout<S: TapeSink>(
    sink: &S,
    options: &WriterOptions,
) -> Result<Read, WriteError<S::Error>> {
    let reader = TapeReader::open(SinkSource(sink)).map_err(WriteError::Read)?;
    let Some(p) = reader.pieces().first() else {
        return Ok((
            Layout {
                entries: BTreeMap::new(),
                gaps: BTreeMap::new(),
                end: 0,
                align: 0,
                gap_max: 0,
                ident: None,
                whole_end: None,
                listed: false,
                proven: Vec::new(),
            },
            None,
            None,
        ));
    };
    if p.start != 0 {
        return Err(WriteError::Read(ReadError::Index(
            crate::IndexError::Invalid("the piece to resume starts the bytes"),
        )));
    }
    let end = p.end;
    let head = reader.head(0).map_err(WriteError::Read)?;
    let mut closed = match (p.closed_end(), &p.close, p.close_offset, &head.head) {
        // a close whose rows go back to one that doesn't read is no base: the piece is read from its start
        (Some(closed_end), Some((close, rows)), Some(close_at), Some(head))
            if close.next.is_none() && !p.rows_lost =>
        {
            Some((closed_end, *close, rows.clone(), close_at, head.clone()))
        }
        _ => None,
    };
    // a closed piece needs its index only for bytes after its tail, the newest values of tracks with chunks, or the
    // seq of a first piece whose close says 0
    let needs_index = match &closed {
        Some((closed_end, close, rows, _, (head, _))) => {
            end > *closed_end
                || rows.iter().any(|r| r.chunks > 0)
                || (rows.is_empty() && head.prev.is_none())
                || close.final_index.is_none()
                || reader.lists_unnamed(p).map_err(WriteError::Read)?
        }
        None => true,
    };
    let mut listed = match needs_index.then(|| reader.entries(0)) {
        None => None,
        Some(Ok(listed)) => Some(listed),
        Some(Err(ReadError::Source(e))) => return Err(WriteError::Read(ReadError::Source(e))),
        Some(Err(_)) if closed.is_some() => None,
        Some(Err(e)) => return Err(WriteError::Read(e)),
    };
    let mut stated = None;
    if let (Some((_, _, rows, close_at, _)), Some(listed)) = (&mut closed, &mut listed)
        && relisted::any(listed, *close_at)
        && !reader
            .misses_blocks(0, *close_at)
            .map_err(WriteError::Read)?
    {
        stated = Some(CloseRows::full(*close_at, rows.iter().copied()));
        relisted::add_uncounted(&reader, listed, *close_at, rows)?;
    }
    let mut entries: BTreeMap<u64, Vec<IndexEntry>> = BTreeMap::new();
    for e in listed.iter().flatten() {
        if let Ok(at) = FromFile::new(e.offset).bounded(end) {
            entries.entry(at).or_default().push(*e);
        }
    }
    // a gap before the newest checkpoint may hold a close the piece goes on after: its blocks are walked by their headers
    let gaps = p.gaps_scanned().collect();
    let base = match closed {
        Some((closed_end, close, rows, close_at, head)) => {
            let mut header = [0u8; HEADER_LEN];
            sink.read_at(close_at, &mut header)
                .map_err(sink_err("reading back the close record's header"))?;
            let id =
                super::block_id(&header).ok_or(WriteError::Block(crate::BlockError::Short {
                    needed: HEADER_LEN,
                }))?;
            // the blocks missing may hold newer values than those listed: none is known then
            let misses = reader
                .misses_blocks(0, close_at)
                .map_err(WriteError::Read)?;
            let listed = listed.as_deref().filter(|_| !misses);
            let mut newest =
                crate::piece::writer::newest_of_piece(&SinkSource(sink), 0, listed, &rows)?;
            newest.count_rows(&reader, 0, (&close, &rows))?;
            let grids = crate::piece::writer::grids_of_piece(&SinkSource(sink), 0, listed)?;
            let before_close: Vec<IndexEntry> = listed
                .into_iter()
                .flatten()
                .filter(|e| e.offset < close_at)
                .copied()
                .collect();
            let puts = crate::index::newest_puts(before_close.iter());
            Some(Base {
                close_at,
                tail_at: closed_end.saturating_sub(wide(TAIL_LEN)),
                close,
                counted: listed.map_or(!rows.is_empty(), |l| l.iter().any(|e| !e.repeat)),
                known: p
                    .short_rows()
                    .cloned()
                    .or(stated)
                    .unwrap_or_else(|| CloseRows::full(close_at, rows.iter().copied())),
                rows,
                head,
                id,
                newest,
                grids,
                puts,
            })
        }
        None => None,
    };
    // a last close that is whole, the piece walked from its start all the same: the close rests on one that doesn't
    // read, or the piece head is lost
    let whole_end = match (p.closed_end(), &p.close, p.close_offset) {
        (Some(_), Some((close, _)), Some(at)) if close.next.is_none() && base.is_none() => Some(at),
        _ => None,
    };
    let misses = match whole_end {
        Some(at) => reader.misses_blocks(0, at).map_err(WriteError::Read)?,
        None => true,
    };
    // the options' layout is the piece's: another one is refused before a byte changes
    let align = match options.layout.gap_max.get() {
        0 => 0,
        _ => u64::from(options.layout.resume_align.get()),
    };
    let ident = head.head.as_ref().map(|(head, _)| head.ident);
    let mut layout = Layout {
        entries,
        gaps,
        end,
        align,
        gap_max: u64::from(options.layout.gap_max.get()),
        ident,
        whole_end,
        listed: whole_end.is_some_and(|_| !misses),
        proven: Vec::new(),
    };
    layout.take_lost_end(sink, p.closed_end())?;
    Ok((layout, p.cut, base))
}

/// The block at `at` in `src` as its header says, when it ends by `end`.
fn header_step<S: TapeSink>(
    src: &S,
    at: u64,
    end: u64,
) -> Result<Option<Step>, WriteError<S::Error>> {
    if end.saturating_sub(at) < wide(HEADER_LEN) {
        return Ok(None);
    }
    let mut header = [0u8; HEADER_LEN];
    src.read_at(at, &mut header)
        .map_err(sink_err("reading back a block header"))?;
    let Ok(len) = block_len(&header) else {
        return Ok(None);
    };
    let step = Step {
        at,
        len: wide(len),
        what: What::Block {
            kind: BlockKind::from_u8(header[5]),
            flags: 0,
            entry_repeat: false,
        },
    };
    Ok((step.end() <= end).then_some(step))
}

/// The layout and producer the puts right after the piece head in `src` name: where a writer puts them, so a resume
/// from a close checks the options against them without reading the piece. At most [HEAD_PUTS_MAX] blocks are read.
fn named_after_head<S: TapeSink>(src: &S, end: u64) -> Result<Named, WriteError<S::Error>> {
    let mut named = Named::default();
    let mut at = 0u64;
    for k in 0..=HEAD_PUTS_MAX {
        let Some(step) = header_step(src, at, end)? else {
            break;
        };
        // the first block is the piece head, the puts follow it
        if k > 0 {
            named.take(src, &step)?;
        }
        at = step.end();
    }
    Ok(named)
}

/// The block of step `s` in `src`, read whole: None for a step of bytes no block explains.
fn block_of<S: TapeSink>(src: &S, s: &Step) -> Result<Option<Vec<u8>>, WriteError<S::Error>> {
    let What::Block { .. } = s.what else {
        return Ok(None);
    };
    // a block step is at most MAX_BLOCK_LEN long
    let len = usize::try_from(s.len).map_err(|_overflow| too_long(s.len))?;
    let mut buf = vec![0u8; len];
    src.read_at(s.at, &mut buf)
        .map_err(sink_err("reading back a block"))?;
    Ok(Some(buf))
}

/// The close record among the steps `ending` that end a write session, read: its offset and what it says.
fn close_in<S: TapeSink>(
    src: &S,
    ending: &[Step],
) -> Result<Option<(u64, Close)>, WriteError<S::Error>> {
    for s in ending {
        if let Some(buf) = block_of(src, s)?
            && let Ok(b) = Block::read(&buf)
            && let Ok(c) = CloseBlock::read(&b)
        {
            return Ok(Some((s.at, c.close())));
        }
    }
    Ok(None)
}

/// A close record's offset and what it says, and its tail's offset.
type WholeClose = ((u64, Close), u64);

/// The close record and tail the steps `ending` end with, when both read whole and the tail names that close and a
/// piece starting the bytes: the close's offset and what it says, and the tail's offset.
fn whole_close<S: TapeSink>(
    src: &S,
    ending: &[Step],
) -> Result<Option<WholeClose>, WriteError<S::Error>> {
    let [.., close_step, tail_step] = ending else {
        return Ok(None);
    };
    let (Some(cb), Some(tb)) = (block_of(src, close_step)?, block_of(src, tail_step)?) else {
        return Ok(None);
    };
    let (Ok(c), Ok(tail)) = (Block::read(&cb), Tail::read(&tb)) else {
        return Ok(None);
    };
    let Ok(close) = CloseBlock::read(&c).map(|c| c.close()) else {
        return Ok(None);
    };
    let whole = tail.ends(&close, close_step.at)
        && u64::from(tail.close_len) == close_step.len
        && tail_step.at == close_step.end();
    Ok(whole.then_some(((close_step.at, close), tail_step.at)))
}

/// Whether step `s` of `src` is an append head going on from the close record `close` at `close_at` and its tail at
/// `tail_at`.
fn appends_to<S: TapeSink>(
    src: &S,
    s: &Step,
    close_at: u64,
    tail_at: u64,
    close: &Close,
) -> Result<bool, WriteError<S::Error>> {
    if close.next.is_some() || s.at != tail_at.saturating_add(wide(TAIL_LEN)) {
        return Ok(false);
    }
    let Some(buf) = block_of(src, s)? else {
        return Ok(false);
    };
    Ok(Block::read(&buf)
        .ok()
        .and_then(|b| AppendHead::read(&b).ok())
        .is_some_and(|h| h.follows(close_at, tail_at, &close.hash)))
}

/// The close the append head `block` at `at` names, its tail right before it: what is known of one that doesn't read.
/// None for any other block.
fn named_by_head<E>(block: &[u8], at: u64) -> Result<Option<LostClose>, WriteError<E>> {
    let b = Block::read(block).map_err(WriteError::Block)?;
    let Some(head) = AppendHead::read(&b)
        .ok()
        .filter(|h| h.tail_offset.checked_add(wide(TAIL_LEN)) == Some(at))
    else {
        return Ok(None);
    };
    Ok(Some(LostClose {
        from: head.close_offset,
        close_at: head.close_offset,
        tail_at: head.tail_offset,
        hash: head.hash,
        id: crate::BlockId::new(b.session, b.seq),
        appended: true,
    }))
}

/// Whether the good block `block` at `at` in the piece is one of its final index blocks.
fn is_final(block: &[u8], at: u64) -> bool {
    Block::read(block).is_ok_and(|b| {
        IndexBlock::read(&b).is_ok_and(|ix| ix.kind() == IndexKind::Final && ix.self_offset() == at)
    })
}

/// The content hash of the bytes of `src` from the lost close `l` to `end`, chained over the hash its tail states: the
/// one a writer that went on before the damage came would have.
fn hash_past_lost<S: TapeSink>(
    src: &S,
    l: &LostClose,
    end: u64,
) -> Result<blake3::Hasher, WriteError<S::Error>> {
    let mut hash = crate::piece::chained(&l.hash);
    walk_piece(
        l.close_at,
        end,
        |at, buf| src.read_at(at, buf),
        |s| match s {
            Walked::Block(b) => {
                hash_block(&mut hash, b, None);
            }
            Walked::Raw(r) => {
                hash.update(r);
            }
        },
    )
    .map_err(sink_err("reading back a lost close to hash"))?;
    Ok(hash)
}

fn too_long<E>(len: u64) -> WriteError<E> {
    WriteError::Block(crate::BlockError::BadLength(
        u32::try_from(len).unwrap_or(u32::MAX),
    ))
}

/// The carry of a piece a resume walks: its head and the run of good blocks after it that belong with the next
/// ([FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT)), ended by any other block or by damage. The first call after the carry
/// puts the definitions it needs and the first copies due in the same run: the live writer counts them as carry too
/// ([TapeWriter::carried_bytes]).
#[derive(Default)]
struct CarryRun {
    /// Every block walked so far is in the carry
    open: bool,
    /// The writer's [TapeWriter::closed_bytes] at the end of the carry
    end: u64,
}

impl CarryRun {
    /// The good block `block` of `kind` walked, `closed` the closed bytes once it is replayed.
    fn saw(&mut self, kind: BlockKind, block: &[u8], closed: u64) {
        self.open = self.open
            && (kind == BlockKind::PieceHead
                || Block::read(block).is_ok_and(|b| b.flags & crate::FLAG_WITH_NEXT != 0));
        if self.open {
            self.end = closed;
        }
    }

    /// The carry of the piece resumed: [Self::end] when a block lies `past_head`, else all it holds, `closed`.
    fn end_of(&self, past_head: bool, closed: u64) -> u64 {
        if past_head { self.end } else { closed }
    }
}
