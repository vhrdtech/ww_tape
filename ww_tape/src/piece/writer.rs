//! [PieceChain]: a recording written as a chain of pieces, cut at chunk boundaries, on files or any store of
//! [PieceStore]: each piece a tape of its own, or all of them back to back in one tape ([PieceTapes]).

use crate::TrackNum;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::time::Duration;
use exact_units::units::Chunk;
use exact_units::{Bytes, Count};

use super::marks::Marks;
use super::{
    AtHand, ChainHoles, CloseReason, ContentHash, EndedNumbers, Holes, OwnerId, PieceHead, PieceId,
    PieceIdent, Place, REMOVED_HOLES_MAX, RemovedHole, TAIL_LEN, TrackStart, UnitHash,
};
use crate::index::{IndexEntry, IndexError, TrackIdent};
use crate::reader::{ByteSource, DefinitionsAt, ReadError, TapeReader};
use crate::sink::{PieceStore, TapeSink, sink_err};
use crate::writer::grids::Grids;
use crate::writer::kept::Kept;
use crate::writer::resume::{SinkSource, distrust_stale, refuse_headless};
use crate::writer::{
    Closed, Newest, NextPiece, Placed, ResumeError, Resumed, TapeWriter, WriteError, WriterOptions,
    block_id,
};
use crate::{ChunkHead, ColumnSpec, Definitions, HEADER_LEN, SessionTag};

/// When a [PieceChain] cuts to a new piece; checked before each chunk and each call of puts.
///
/// Zero or None turns a limit off. A piece that holds its carry alone ([TapeWriter::data_bytes] 0) is never cut: a cut
/// then would start the same piece again.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct CutPolicy {
    /// Once a piece holds this many bytes past its carry, the final index and the close's rows it will list counted
    /// ([TapeWriter::data_bytes]), or would with the first copies the next call writes
    /// ([TapeWriter::first_copies_len]). A carry larger than this makes pieces of the carry and this many bytes.
    pub bytes: Bytes<u64>,
    /// Once a piece holds this many chunk blocks.
    pub chunks: Count<Chunk, u64>,
    /// Once a piece is this old (since it was started or resumed).
    pub interval: Option<Duration>,
}

/// What a piece may hold past [CutPolicy::bytes]: the chunk or call that takes it over the limit with its final index
/// entries, the close and the tail.
///
/// The first copies due at its end ([TapeWriter::first_copies_len]) come on top.
pub const CUT_SLACK: Bytes<u64> = Bytes::new(1 << 20);

/// Refuse a resumed piece of a chain that kept blocks but no piece head: its head is damaged, and a piece without
/// one has no link to the chain and can't be cut. A piece cut off inside its head keeps nothing and starts again.
fn headed<S: TapeSink>(writer: &TapeWriter<S>) -> Result<(), WriteError<S::Error>> {
    if writer.bytes() != 0 && !writer.has_head() {
        return Err(WriteError::Index(IndexError::Invalid(
            "the last piece of the chain has no readable piece head",
        )));
    }
    Ok(())
}

/// Ask a new piece's sink to make room for a piece cut by `cut`, see [TapeSink::reserve]: a memory sink then never
/// grows by doubling under its write lock while readers read.
fn reserve_piece<S: TapeSink>(writer: &mut TapeWriter<S>, cut: CutPolicy) {
    if cut.bytes.get() > 0 {
        writer.reserve(cut.bytes.saturating_add(CUT_SLACK).get());
    }
}

/// Where [PieceChain::write_chunk] placed the chunk: the seq of the piece it landed in ([PieceChain::seq] by the
/// time the call returns, past a cut when one happened) and where in that piece.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ChunkPlaced {
    pub seq: u64,
    pub offset: u64,
    pub len: u32,
    /// The chunk's unit hash as the writer states it ([Placed::unit]).
    pub unit: UnitHash,
}

/// How a [PieceChain] keeps its pieces in its [PieceStore].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum PieceTapes {
    /// Each piece a tape of its own, piece `seq` under [PieceStore::key_of] (`seq`): a file per piece in a directory.
    #[default]
    Each,
    /// All pieces back to back in one tape, under [PieceStore::key_of] (0): one file. A cut starts the next piece right
    /// behind the last ([TapeWriter::cut_in_place]); a resume goes on in the last piece when it is unclosed, else
    /// starts a new one behind it.
    One,
}

/// A closed piece of a [PieceChain]: the key of the tape it is in, and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainPiece<K> {
    /// The tape: the piece's own, or the one holding every piece ([Closed::start] says where it starts there).
    pub tape: K,
    pub piece: Closed,
}

/// The pieces [PieceChain::remove] took off the chain but could not take out of the store, and why.
///
/// A piece file whose delete failed (a read-only directory, a busy file) is one. The chain writes on; the next removal
/// tries them again ([PieceChain::left]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "the pieces left are still in the store"]
pub struct PiecesLeft<K, E> {
    /// The pieces left, oldest first: the first is the one whose removal failed, the others come after it.
    pub pieces: Vec<ChainPiece<K>>,
    /// The store's error of the first ([PieceStore::remove], or [PieceStore::drop_front] in a chain in one tape).
    pub error: E,
}

/// Pieces of a chain named as removed in a close that is on the disk: only now may their tapes be deleted.
///
/// [PieceChain::take_deletable] alone makes one, so nothing is deleted before the chain reads without it. It may go to
/// another thread, with a store of its own over the same tapes. What comes of it goes back to the chain
/// ([PieceChain::deleted]). Dropped, it deletes nothing: the pieces stay in the store, and a resume finds them
/// ([PieceChain::left]).
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the pieces stay in the store until they are deleted"]
pub struct Deletable<K> {
    pieces: Vec<ChainPiece<K>>,
}

impl<K> Deletable<K> {
    /// The pieces, oldest first.
    pub fn pieces(&self) -> &[ChainPiece<K>] {
        &self.pieces
    }

    /// Take the pieces out of `store` ([PieceStore::remove]), oldest first, up to the first it fails to take.
    pub fn delete_from<T: PieceStore<Key = K>>(self, store: &mut T) -> Deleted<K, T::Error>
    where
        K: Ord + Clone + core::fmt::Debug,
    {
        self.delete_with(|tape| store.remove(tape).map(|_was_there| ()))
    }

    /// Delete the tape of each piece by `delete`, oldest first, up to the first that fails.
    ///
    /// `delete` returns once the delete is durable. The order matters: a resume knows a piece a crash left by the
    /// pieces after it.
    pub fn delete_with<E>(self, mut delete: impl FnMut(&K) -> Result<(), E>) -> Deleted<K, E> {
        let mut gone = Vec::with_capacity(self.pieces.len());
        let mut rest = self.pieces.into_iter();
        while let Some(c) = rest.next() {
            if let Err(error) = delete(&c.tape) {
                let pieces = core::iter::once(c).chain(rest).collect();
                return Deleted {
                    gone,
                    left: Some(PiecesLeft { pieces, error }),
                };
            }
            gone.extend(seq_of(&c));
        }
        Deleted { gone, left: None }
    }
}

/// What came of a [Deletable]: for [PieceChain::deleted].
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the chain keeps a row for these pieces until it is told that they are gone"]
pub struct Deleted<K, E> {
    /// The sequence numbers of the pieces deleted
    gone: Vec<u64>,
    left: Option<PiecesLeft<K, E>>,
}

impl<K, E> Deleted<K, E> {
    /// The sequence numbers of the pieces deleted, ascending.
    pub fn gone(&self) -> &[u64] {
        &self.gone
    }

    /// The pieces not deleted and why; None when all are gone.
    pub fn left(&self) -> Option<&PiecesLeft<K, E>> {
        self.left.as_ref()
    }
}

/// A tape found in a hole of removed pieces that nothing shows to be the piece removed ([PieceChain::unproven]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnprovenPiece<K> {
    /// The tape: where it lies.
    pub tape: K,
    /// The sequence number the store gives it.
    pub seq: u64,
    /// The bytes it holds.
    pub bytes: Bytes<u64>,
}

/// The pieces a removal asks for, by sequence number ([PieceChain::at_hand]).
#[derive(Default)]
struct Asked {
    /// Closed pieces of the chain
    gone: BTreeSet<u64>,
    /// Pieces named before, their tapes not deleted yet
    again: BTreeSet<u64>,
}

/// The sequence number of a closed piece; None for one without a head, which is in no chain.
fn seq_of<K>(c: &ChainPiece<K>) -> Option<u64> {
    c.piece.ident.map(|i| i.seq)
}

/// The [PiecesLeft] of a chain in store `T`.
type LeftIn<T> = PiecesLeft<<T as PieceStore>::Key, <T as PieceStore>::Error>;

/// Writes one recording as pieces on the tapes of a [PieceStore] (files by default), each piece a tape of its
/// own or all in one ([PieceTapes]), cutting by a [CutPolicy] before a chunk.
pub struct PieceChain<T: PieceStore> {
    store: T,
    pieces: PieceTapes,
    /// None after a failed cut: the chain takes no more blocks
    writer: Option<TapeWriter<T::Sink>>,
    cut: CutPolicy,
    /// When the current piece was started or resumed, by its writer's clock
    started: Option<Duration>,
    seq: u64,
    closed: Vec<ChainPiece<T::Key>>,
    /// Pieces removed whose tapes are still in the store, by sequence number: taken out at the next removal
    left: Vec<ChainPiece<T::Key>>,
    /// Pieces named as removed in the piece being written ([Self::name_removed]), whose rows no synced close holds yet
    waiting: Vec<ChainPiece<T::Key>>,
    /// Pieces named as removed whose rows a synced close holds: handed out by [Self::take_deletable]
    deletable: Vec<ChainPiece<T::Key>>,
    /// Pieces handed out ([Deletable]) whose [Deleted] has not come back, by sequence number
    handed_out: BTreeSet<u64>,
    /// The holes the pieces removed leave after the lowest piece at hand
    holes: ChainHoles,
    /// Pieces a resume found in a hole that nothing shows to be the ones removed
    unproven: Vec<UnprovenPiece<T::Key>>,
    /// The definitions of the piece before in the one tape of a chain, read by a resume that found the last piece
    /// without the carry of its cut ([Self::put_lost_carry]): the writer holds the tape from then on
    before: Option<Definitions>,
    /// The piece a resume wrote on, until a removal looked whether it holds its carry ([Self::mend_carry])
    unchecked: Option<u64>,
    /// What each piece's own head says of ended tracks, for the rows a cut leaves out ([marks](super::marks))
    marks: Marks,
}

/// Options of a new [PieceChain].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ChainOptions {
    /// Each piece's writer.
    pub writer: WriterOptions,
    pub cut: CutPolicy,
    /// A tape per piece, or all pieces in one.
    pub tapes: PieceTapes,
}

impl<T: PieceStore> PieceChain<T> {
    /// Start chain `chain` of `owner` in `store` with its first piece, id [PieceId::first_of] `(owner, chain)`;
    /// `tracks` say where items of tracks carried over from elsewhere continue (empty for a new recording). Each
    /// chain of a owner takes its own number, so its pieces and session tag are its own. With [PieceTapes::One] the
    /// tape that holds every piece is made with [PieceStore::create_whole].
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a chain's constructors take their options by value, as TapeWriter::resume_on does"
    )]
    pub fn create_on(
        mut store: T,
        owner: OwnerId,
        chain: u64,
        tracks: &[TrackStart],
        options: ChainOptions,
    ) -> Result<Self, WriteError<T::Error>> {
        let first = store.key_of(0);
        let sink = match options.tapes {
            PieceTapes::Each => store
                .create(&first)
                .map_err(sink_err("creating the first piece"))?,
            PieceTapes::One => store
                .create_whole(&first)
                .map_err(sink_err("creating the tape of the chain"))?,
        };
        let mut writer = TapeWriter::create_on(sink, options.writer.sync);
        writer.apply(&options.writer)?;
        reserve_piece(&mut writer, options.cut);
        let head = first_head(owner, chain, options.writer.integrity);
        writer.begin_piece(&head, tracks)?;
        let mut marks = Marks::default();
        marks.note(&head, tracks, false);
        Ok(Self {
            store,
            pieces: options.tapes,
            writer: Some(writer),
            cut: options.cut,
            started: options.writer.clock.now(),
            seq: 0,
            closed: Vec::new(),
            left: Vec::new(),
            waiting: Vec::new(),
            deletable: Vec::new(),
            handed_out: BTreeSet::new(),
            holes: ChainHoles::default(),
            unproven: Vec::new(),
            before: None,
            unchecked: None,
            marks,
        })
    }

    /// Reopen chain `chain` of `owner` in `store` to write on, after a crash or after its close, from the lowest piece
    /// there ([PieceStore::first_from]): the pieces before it were deleted (a head cut). A hole between pieces is walked
    /// over when the closes at hand name its pieces as removed on purpose and link both ends, as
    /// [ChainLink::Removed](super::ChainLink::Removed); any other is refused ([ResumeError::Gap]). A piece still there
    /// inside such a hole is no piece of the chain: one of the pieces removed ([Self::left]), or a tape that nothing
    /// shows to be one ([Self::unproven]). The pieces closed by
    /// a cut are read from their tails ([Self::closed]), the last piece is resumed ([TapeWriter::resume_on]): an
    /// unclosed one goes on after its last good block, a closed one is written on after its last close record. After
    /// a crash between a cut's close and the next piece's start, the next piece is started as the cut would have.
    /// `options` are the ones the chain was written with. A piece cut whole that a crash left unmarked
    /// ([ResumeError::Continued]) is marked and read as closed.
    ///
    /// With [PieceTapes::One] the chain is in one tape, and its last piece is resumed with the same rules as a piece
    /// of its own: only a torn end is cut, and a resume that would drop more is refused. An application that starts
    /// every write session in a piece of its own gives the calls a resume asks for again, then cuts
    /// ([Self::cut_now]).
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a chain's constructors take their options by value, as TapeWriter::resume_on does"
    )]
    pub fn resume_on(
        store: T,
        owner: OwnerId,
        chain: u64,
        options: ChainOptions,
    ) -> Result<(Self, Resumed), WriteError<T::Error>> {
        match options.tapes {
            PieceTapes::Each => Self::resume_each(store, owner, chain, &options),
            PieceTapes::One => Self::resume_one(store, owner, chain, &options),
        }
    }

    /// [Self::resume_on] of a chain whose pieces are tapes of their own. The pieces are read first and the holes
    /// between them checked; only then is a piece written: a piece cut whole that a crash left unmarked, or torn after
    /// its tail, is made so, and the last piece is resumed. A resume refused for the chain (a hole, a lost head, a last
    /// piece whose head doesn't read and whose bytes its own resume refuses) writes nothing. A repair that refuses (a
    /// good block after a torn cut piece's tail, or damage there) comes after the repairs before it, and a refusal by
    /// the last piece's own resume ([TapeWriter::resume_on]) after all of them: the bytes after a cut piece's tail are
    /// dropped and its closed mark set, as any later resume would do.
    fn resume_each(
        mut store: T,
        owner: OwnerId,
        chain: u64,
        options: &ChainOptions,
    ) -> Result<(Self, Resumed), WriteError<T::Error>> {
        let (walk, key, reopened, left, unproven, left_marks) = {
            let WalkLeft {
                walk,
                left,
                unproven,
                marks,
            } = walk_over_left(&mut store)?;
            // the last piece's head unread, no piece just before it to start it again (deleted, or a hole): refused,
            // with its own bytes' refusal when they are more than a head a crash cut off
            let unread = walk.last_seen.as_ref().is_some_and(|s| s.head.is_none());
            let after_gap = walk.gaps.last().is_some_and(|g| g.1 == walk.seq);
            let headless = unread && (after_gap || (walk.closed.is_empty() && walk.seq != 0));
            if headless {
                let key = store.key_of(walk.seq);
                if let Some(sink) = store
                    .reopen(&key)
                    .map_err(sink_err("reopening the last piece"))?
                {
                    refuse_headless(&sink)?;
                }
            }
            check_gaps(&walk.closed, walk.last_seen.as_ref(), &walk.gaps)?;
            if headless {
                return Err(WriteError::Resume(ResumeError::HeadLost {
                    seq: Some(walk.seq),
                }));
            }
            // the holes hold: the pieces cut whole that a crash left unmarked or torn after their tail are made so
            for key in &walk.repair {
                let Some(sink) = store
                    .reopen(key)
                    .map_err(sink_err("reopening a piece cut whole"))?
                else {
                    continue;
                };
                match TapeWriter::resume_on(sink, options.writer.clone()) {
                    Err(WriteError::Resume(ResumeError::Continued { .. })) => {}
                    Err(e) => return Err(e),
                    Ok(_) => {
                        return Err(WriteError::Index(IndexError::Invalid(
                            "a piece read as cut resumes as unclosed",
                        )));
                    }
                }
            }
            let key = store.key_of(walk.seq);
            if walk.last_seen.is_none() {
                (walk, key, None, left, unproven, marks)
            } else {
                let sink = store
                    .reopen(&key)
                    .map_err(sink_err("reopening the last piece"))?
                    .ok_or(WriteError::Index(IndexError::Invalid(
                        "the last piece of the chain is gone",
                    )))?;
                // the walk read every piece closed by a cut as closed: the last piece isn't one
                let r = TapeWriter::resume_on(sink, options.writer.clone())?;
                (walk, key, Some(r), left, unproven, marks)
            }
        };
        let holes = chain_holes(&walk, &left);
        let mut marks = left_marks;
        let seen_rows = walk.last_seen.as_ref().map(|s| s.removed.clone());
        let Walk {
            closed,
            gaps,
            seq,
            numbers,
            ..
        } = walk;
        let newest = newest_in(&closed, |done, e, buf| {
            let src = store
                .closed(&done.tape)
                .map_err(sink_err("opening a closed piece"))?
                .ok_or(WriteError::Index(IndexError::Invalid(
                    "a closed piece of the chain is gone",
                )))?;
            read_listed(&src, done.piece.start, e, buf)
        })?;
        let grids = grids_in(&closed, |done, e| {
            let src = store
                .closed(&done.tape)
                .map_err(sink_err("opening a closed piece"))?
                .ok_or(WriteError::Index(IndexError::Invalid(
                    "a closed piece of the chain is gone",
                )))?;
            listed_head(&src, done.piece.start, e)
        })?;
        let (mut writer, resumed) = if let Some((mut w, resumed)) = reopened {
            headed(&w)?;
            reserve_piece(&mut w, options.cut);
            if w.bytes() == 0 {
                // cut off inside its head: the piece starts again (a first piece without carried-over tracks),
                // unless the piece before it is gone
                let after_gap = gaps.last().is_some_and(|g| g.1 == seq);
                match closed.last() {
                    _ if after_gap => {
                        return Err(WriteError::Resume(ResumeError::HeadLost { seq: Some(seq) }));
                    }
                    None if seq != 0 => {
                        return Err(WriteError::Resume(ResumeError::HeadLost { seq: Some(seq) }));
                    }
                    None => {
                        w.begin_piece(&first_head(owner, chain, options.writer.integrity), &[])?;
                    }
                    Some((done, last)) => w.begin_next(next_piece(&done.piece, last)?)?,
                }
            } else if let Some((_, last)) = closed.last() {
                w.keep_after(last.kept.clone());
            }
            (w, resumed)
        } else {
            let Some((done, last)) = closed.last() else {
                return Err(WriteError::Resume(ResumeError::NoPiece));
            };
            let next = next_piece(&done.piece, last)?;
            let sink = store
                .create(&key)
                .map_err(sink_err("creating the next piece"))?;
            let mut w = TapeWriter::start_next(sink, &options.writer, next)?;
            reserve_piece(&mut w, options.cut);
            let resumed = Resumed::started(w.bytes());
            (w, resumed)
        };
        writer.take_newest(&newest);
        writer.take_grids(&grids);
        // a close whose tail a crash took is cut off with its rows: the holes it named are named again, and nothing in
        // them is deleted before a close holds them
        let cut_off: Vec<RemovedHole> = seen_rows
            .into_iter()
            .flatten()
            .filter(|h| h.last < seq && !writer.removed().contains(h))
            .collect();
        writer.record_holes(&cut_off)?;
        let resumed = numbers.under(resumed);
        note_read(&mut marks, &closed);
        note_written(&mut marks, &writer);
        Ok((
            Self {
                store,
                pieces: options.tapes,
                writer: Some(writer),
                cut: options.cut,
                started: options.writer.clock.now(),
                seq,
                closed: closed.into_iter().map(|(f, _)| f).collect(),
                left,
                waiting: Vec::new(),
                deletable: Vec::new(),
                handed_out: BTreeSet::new(),
                holes,
                unproven,
                before: None,
                unchecked: Some(seq),
                marks,
            },
            resumed,
        ))
    }

    /// [Self::resume_on] of a chain whose pieces are all in one tape.
    fn resume_one(
        mut store: T,
        owner: OwnerId,
        chain: u64,
        options: &ChainOptions,
    ) -> Result<(Self, Resumed), WriteError<T::Error>> {
        let key = store.key_of(0);
        let Some(mut sink) = store
            .open_whole(&key)
            .map_err(sink_err("opening the tape of the chain"))?
        else {
            return Err(WriteError::Resume(ResumeError::NoPiece));
        };
        let size = sink
            .size()
            .map_err(crate::sink::sink_err("reading the length to resume"))?;
        let (mut closed, numbers, before) = closed_in(&sink, &key)?;
        // a last piece the chain doesn't go on from is written on, after its last close record
        if closed.last().is_some_and(|(_, last)| !last.continued) {
            closed.pop();
        }
        let newest = newest_in(&closed, |done, e, buf| {
            read_listed(&SinkSource(&sink), done.piece.start, e, buf)
        })?;
        let grids = grids_in(&closed, |done, e| {
            listed_head(&SinkSource(&sink), done.piece.start, e)
        })?;
        // the bytes after the last piece cut: the last piece, or every byte the tape keeps
        let open_at = match closed.last() {
            Some((f, _)) => f
                .piece
                .start
                .checked_add(f.piece.len)
                .ok_or_else(too_many)?,
            None => sink
                .front()
                .map_err(crate::sink::sink_err("finding the tape's first byte"))?,
        };
        sink.rebase(open_at)
            .map_err(crate::sink::sink_err("finding the last piece"))?;
        let (mut writer, resumed) = if open_at < size || closed.is_empty() {
            let (mut w, resumed) = TapeWriter::resume_on(sink, options.writer.clone())?;
            headed(&w)?;
            reserve_piece(&mut w, options.cut);
            if w.bytes() == 0 {
                // cut off inside its head: the piece starts again, unless the pieces before it were dropped
                match closed.last() {
                    None if open_at != 0 => {
                        return Err(WriteError::Resume(ResumeError::HeadLost { seq: None }));
                    }
                    None => {
                        w.begin_piece(&first_head(owner, chain, options.writer.integrity), &[])?;
                    }
                    Some((done, last)) => w.begin_next(next_piece(&done.piece, last)?)?,
                }
            } else if let Some((_, last)) = closed.last() {
                w.keep_after(last.kept.clone());
            }
            (w, resumed)
        } else {
            let Some((done, last)) = closed.last() else {
                return Err(WriteError::Index(IndexError::Invalid(
                    "a file of closed pieces holds one",
                )));
            };
            let next = next_piece(&done.piece, last)?;
            let mut w = TapeWriter::start_next(sink, &options.writer, next)?;
            reserve_piece(&mut w, options.cut);
            let resumed = Resumed::started(w.bytes());
            (w, resumed)
        };
        writer.take_newest(&newest);
        writer.take_grids(&grids);
        let resumed = numbers.under(resumed);
        // the pieces before the first at hand may be dropped: the seq is the head's
        let seq = writer
            .piece_head()
            .map(|h| h.ident.seq)
            .ok_or(WriteError::Index(IndexError::Invalid(
                "the last piece of the chain has no readable piece head",
            )))?;
        let mut marks = Marks::default();
        note_read(&mut marks, &closed);
        note_written(&mut marks, &writer);
        Ok((
            Self {
                store,
                pieces: options.tapes,
                writer: Some(writer),
                cut: options.cut,
                started: options.writer.clock.now(),
                seq,
                closed: closed.into_iter().map(|(f, _)| f).collect(),
                left: Vec::new(),
                waiting: Vec::new(),
                deletable: Vec::new(),
                handed_out: BTreeSet::new(),
                holes: ChainHoles::default(),
                unproven: Vec::new(),
                before,
                unchecked: Some(seq),
                marks,
            },
            resumed,
        ))
    }

    /// The piece being written; [WriteError::Failed] after a failed cut.
    pub fn writer(&mut self) -> Result<&mut TapeWriter<T::Sink>, WriteError<T::Error>> {
        self.writer.as_mut().ok_or(WriteError::Failed)
    }

    /// The item number the next chunk of track `track` starts at, as the writer of the open piece says
    /// ([TapeWriter::next_item]); None once the chain failed or closed.
    pub fn next_item(&self, defs: &Definitions, track: TrackNum) -> Option<crate::ItemNum> {
        self.writer.as_ref().map(|w| w.next_item(defs, track))
    }

    /// The pieces closed so far, those before a resume included.
    pub fn closed(&self) -> &[ChainPiece<T::Key>] {
        &self.closed
    }

    /// When the chain cuts.
    pub fn cut_policy(&self) -> CutPolicy {
        self.cut
    }

    /// Cut by `cut` from the next chunk or call of puts on: a store that moves from memory to a file while it is
    /// written changes the size of its pieces so.
    ///
    /// Nothing is written and nothing is cut here. The limits of `cut` count for the whole piece being written, what
    /// it holds already included, so a piece past them is cut before the next chunk or call of puts. An
    /// [interval](CutPolicy::interval) counts from the start of that piece, or from its resume. A tape in memory keeps
    /// the room it reserved for that piece; the next one reserves its room by `cut`.
    pub fn set_cut_policy(&mut self, cut: CutPolicy) {
        self.cut = cut;
    }

    /// Sequence number of the piece being written.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The store of the pieces' tapes, for reading them ([crate::MemPieces::get]).
    pub fn store(&self) -> &T {
        &self.store
    }

    /// The store of the pieces' tapes, to set what the next piece's tape is created with before a cut
    /// ([FilePieces::set_next_label](https://docs.rs/ww_tape_fs)): the chain's pieces and their keys stay as they are.
    pub fn store_mut(&mut self) -> &mut T {
        &mut self.store
    }

    /// The key of the tape piece `seq` is in.
    fn tape_of(&self, seq: u64) -> T::Key {
        match self.pieces {
            PieceTapes::Each => self.store.key_of(seq),
            PieceTapes::One => self.store.key_of(0),
        }
    }

    /// `call` on the writer; when the piece lists all the state entries it may ([IndexError::StateEntries]), again
    /// on a new piece. A call refused so has written nothing: it checks its room first. The new piece carries the
    /// definitions of the call's tracks first ([TapeWriter::want]), so the call fits it. A call the writer refuses
    /// as input ([crate::InputError]) is checked before its room, so it never cuts. Nor does a call refused by a piece
    /// that holds its carry alone, made for the call's tracks: a cut would make the same piece.
    fn with_room<R>(
        &mut self,
        defs: &Definitions,
        mut call: impl FnMut(&mut TapeWriter<T::Sink>) -> Result<R, WriteError<T::Error>>,
    ) -> Result<R, WriteError<T::Error>> {
        match call(self.writer()?) {
            // a cut inside a unit would split it: the call fails instead
            Err(WriteError::Index(IndexError::StateEntries { .. }))
                if self
                    .writer
                    .as_ref()
                    .is_some_and(|w| !w.unit_open() && w.cut_makes_progress()) =>
            {
                self.cut_now(defs)?;
                call(self.writer()?)
            }
            r => r,
        }
    }

    /// A whole block ([TapeWriter::write_block]); a chunk block in a new piece when [Self::cut_due].
    pub fn write_block(
        &mut self,
        defs: &Definitions,
        block: &[u8],
    ) -> Result<(), WriteError<T::Error>> {
        self.cut_for_block(defs, block)?;
        self.with_room(defs, |w| w.write_block(defs, block))
            .map(|_| ())
    }

    /// Pass on a live producer's block ([TapeWriter::relay_block]), its definitions held in `defs`; a chunk block in
    /// a new piece when [Self::cut_due]. When the piece lists all the state entries it may, again on a new piece.
    pub fn relay_block(
        &mut self,
        defs: &mut Definitions,
        block: &[u8],
    ) -> Result<(), WriteError<T::Error>> {
        self.cut_for_block(defs, block)?;
        match self.writer()?.relay_block(defs, block) {
            Err(WriteError::Index(IndexError::StateEntries { .. }))
                if self
                    .writer
                    .as_ref()
                    .is_some_and(TapeWriter::cut_makes_progress) =>
            {
                self.cut_now(defs)?;
                self.writer()?.relay_block(defs, block)
            }
            r => r,
        }
    }

    /// A producer's block as the writer's own ([TapeWriter::adopt_block]); a chunk block in a new piece when
    /// [Self::cut_due].
    pub fn adopt_block(
        &mut self,
        defs: &Definitions,
        block: &[u8],
    ) -> Result<(), WriteError<T::Error>> {
        self.cut_for_block(defs, block)?;
        self.with_room(defs, |w| w.adopt_block(defs, block))
            .map(|_| ())
    }

    /// Cut before the chunk block `block` when [Self::cut_due]; any other block, or one that doesn't read, writes on
    /// in the piece (the writer refuses a bad block).
    fn cut_for_block(
        &mut self,
        defs: &Definitions,
        block: &[u8],
    ) -> Result<(), WriteError<T::Error>> {
        if !self.cut_due_for(defs) {
            return Ok(());
        }
        let chunk = crate::Block::read(block)
            .ok()
            .and_then(|b| b.chunk().map(|c| c.head().track_number));
        match chunk {
            Some(track) => self.cut_for(defs, track),
            None => Ok(()),
        }
    }

    /// Cut before a chunk of `track`, due by the policy: refused before the cut when the chunk's definitions fit no
    /// piece; the next piece carries `track` first.
    fn cut_for(&mut self, defs: &Definitions, track: TrackNum) -> Result<(), WriteError<T::Error>> {
        let w = self.writer()?;
        w.admit_data(defs, &[track])?;
        w.want(&[track]);
        self.cut_now(defs)
    }

    /// Cut before a call of puts on `tracks` when [Self::cut_due]: refused before the cut when their definitions
    /// fit no piece; the next piece carries `tracks` first. So a chain of puts alone is cut by its policy too.
    fn cut_for_puts(
        &mut self,
        defs: &Definitions,
        tracks: &[TrackNum],
    ) -> Result<(), WriteError<T::Error>> {
        if !self.cut_due_for(defs) {
            return Ok(());
        }
        let w = self.writer()?;
        w.admit_data(defs, tracks)?;
        w.want(tracks);
        self.cut_now(defs)
    }

    /// Put a state track's item ([TapeWriter::put]), in a new piece when [Self::cut_due].
    pub fn put(
        &mut self,
        defs: &Definitions,
        track: TrackNum,
        ticks: i64,
        item: &[u8],
    ) -> Result<bool, WriteError<T::Error>> {
        self.cut_for_puts(defs, &[track])?;
        self.with_room(defs, |w| w.put(defs, track, ticks, item))
    }

    /// Put a key's value on a keyed state track ([TapeWriter::put_key]).
    pub fn put_key(
        &mut self,
        defs: &Definitions,
        track: TrackNum,
        ticks: i64,
        key: &[u8],
        value: &[u8],
    ) -> Result<bool, WriteError<T::Error>> {
        self.with_room(defs, |w| w.put_key(defs, track, ticks, key, value))
    }

    /// Put a key's deletion on a keyed state track ([TapeWriter::delete_key]).
    pub fn delete_key(
        &mut self,
        defs: &Definitions,
        track: TrackNum,
        ticks: i64,
        key: &[u8],
    ) -> Result<bool, WriteError<T::Error>> {
        self.with_room(defs, |w| w.delete_key(defs, track, ticks, key))
    }

    /// Put a group of state tracks' items, taken whole or not at all ([TapeWriter::put_group]). When the piece has no
    /// room for the group's state entries, the chain cuts before it and puts it whole in the new piece: never a cut
    /// inside it. In a new piece when [Self::cut_due].
    pub fn put_group(
        &mut self,
        defs: &Definitions,
        puts: &[crate::GroupPut<'_>],
    ) -> Result<Vec<bool>, WriteError<T::Error>> {
        let tracks: Vec<TrackNum> = puts.iter().map(|p| p.track).collect();
        self.cut_for_puts(defs, &tracks)?;
        self.with_room(defs, |w| w.put_group(defs, puts))
    }

    /// Put a typed item ([TapeWriter::put_item]), in a new piece when [Self::cut_due].
    pub fn put_item(
        &mut self,
        defs: &Definitions,
        item: &crate::TypedItem<'_>,
    ) -> Result<bool, WriteError<T::Error>> {
        self.cut_for_puts(defs, &[])?;
        self.with_room(defs, |w| w.put_item(defs, item))
    }

    /// Put the definitions of tracks with no data ([TapeWriter::put_definitions]), in a new piece when
    /// [Self::cut_due].
    pub fn put_definitions(
        &mut self,
        defs: &Definitions,
        tracks: &[TrackNum],
    ) -> Result<bool, WriteError<T::Error>> {
        self.cut_for_puts(defs, tracks)?;
        self.with_room(defs, |w| w.put_definitions(defs, tracks))
    }

    /// A small block placed in the next gap ([TapeWriter::defer_block]).
    /// When the piece has no room for the state entries of the definitions it needs, on a new piece.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the signature of TapeWriter::defer_block, which keeps the block; the chain copies it for a retry"
    )]
    pub fn defer_block(
        &mut self,
        defs: &Definitions,
        block: Vec<u8>,
    ) -> Result<(), WriteError<T::Error>> {
        // a small block: a copy for the retry costs little
        self.with_room(defs, |w| w.defer_block(defs, block.clone()))
    }

    /// Whether the policy says the current piece is full: checked before a chunk and a call of puts, by its bytes past
    /// its carry ([TapeWriter::data_bytes]), its chunk blocks ([TapeWriter::chunks], whoever wrote them) and its age.
    /// False after a failed cut, and while the piece holds its carry alone: a cut must make progress.
    pub fn cut_due(&self) -> bool {
        let Some(w) = self.writer.as_ref() else {
            return false;
        };
        // never inside a unit ([TapeWriter::write_chunk_unit])
        if w.unit_open() {
            return false;
        }
        let data = w.data_bytes();
        if data == 0 {
            return false;
        }
        let c = self.cut;
        (c.bytes.get() > 0 && data >= c.bytes.get())
            || (c.chunks.get() > 0 && w.chunks() >= c.chunks.get())
            || c.interval
                .is_some_and(|t| w.clock().passed(self.started, t))
    }

    /// [Self::cut_due] before a call given `defs`, with the first copies it would write in its run counted as its
    /// data ([TapeWriter::first_copies_len]): a piece cut by bytes so ends within its carry, its budget, the
    /// call over it and the copies due at its end, which the cut writes. The copies never cut a piece that holds its
    /// carry alone, so a cut makes progress.
    fn cut_due_for(&self, defs: &Definitions) -> bool {
        if self.cut_due() {
            return true;
        }
        let Some(w) = self.writer.as_ref() else {
            return false;
        };
        let budget = self.cut.bytes.get();
        let data = w.data_bytes();
        if budget == 0 || data == 0 || w.unit_open() {
            return false;
        }
        data.saturating_add(w.first_copies_len(defs)) > budget
    }

    /// A chunk ([TapeWriter::write_chunk]), in a new piece when [Self::cut_due]: a cut happens before a chunk, never
    /// after the last one, so no piece is left empty. A chunk whose definitions fit no piece
    /// ([crate::InputError::CarriedEntries]) is refused before that cut, so it cuts no piece either. Where it landed.
    pub fn write_chunk(
        &mut self,
        defs: &Definitions,
        head: &ChunkHead,
        columns: &[(ColumnSpec, &[u8])],
    ) -> Result<ChunkPlaced, WriteError<T::Error>> {
        self.write_chunk_as(defs, head, columns, None)
    }

    /// [Self::write_chunk] with the hash of its payload given ([TapeWriter::write_chunk_hashed]).
    /// The level of the pieces the chain starts ([WriterOptions::integrity]): below [Integrity::Full](crate::Integrity::Full)
    /// a producer need not hash payloads for [Self::write_chunk_hashed]. None after a failed cut.
    pub fn integrity(&self) -> Option<crate::Integrity> {
        self.writer.as_ref().map(|w| w.options().integrity)
    }

    pub fn write_chunk_hashed(
        &mut self,
        defs: &Definitions,
        head: &ChunkHead,
        columns: &[(ColumnSpec, &[u8])],
        payload_hash: [u8; 32],
    ) -> Result<ChunkPlaced, WriteError<T::Error>> {
        self.write_chunk_as(defs, head, columns, Some(payload_hash))
    }

    /// Chunks of one track that belong together, as a grid tile chunk and its overview chunks do
    /// ([grid](crate::grid#overviews)), written as one unit ([TapeWriter::write_chunk_unit]) in one piece: a cut by
    /// the policy comes before the unit when due, never inside it, so the policy counts the unit's bytes and chunks
    /// as one. Where each landed.
    pub fn write_unit(
        &mut self,
        defs: &Definitions,
        chunks: &[crate::UnitChunk<'_>],
    ) -> Result<Vec<ChunkPlaced>, WriteError<T::Error>> {
        if self.cut_due_for(defs) {
            let track = chunks.first().map(|c| c.head.track_number);
            if let Some(track) = track {
                self.cut_for(defs, track)?;
            }
        }
        let placed = self.with_room(defs, |w| w.write_chunk_unit(defs, chunks))?;
        Ok(placed
            .into_iter()
            .map(|Placed { offset, len, unit }| ChunkPlaced {
                seq: self.seq,
                offset,
                len,
                unit,
            })
            .collect())
    }

    fn write_chunk_as(
        &mut self,
        defs: &Definitions,
        head: &ChunkHead,
        columns: &[(ColumnSpec, &[u8])],
        payload_hash: Option<[u8; 32]>,
    ) -> Result<ChunkPlaced, WriteError<T::Error>> {
        if self.cut_due_for(defs) {
            self.cut_for(defs, head.track_number)?;
        }
        self.place_chunk(defs, head, columns, payload_hash)
    }

    /// Write a chunk into the current piece, or the next when its definitions fit no room left.
    fn place_chunk(
        &mut self,
        defs: &Definitions,
        head: &ChunkHead,
        columns: &[(ColumnSpec, &[u8])],
        payload_hash: Option<[u8; 32]>,
    ) -> Result<ChunkPlaced, WriteError<T::Error>> {
        let Placed { offset, len, unit } = self.with_room(defs, |w| match payload_hash {
            Some(h) => w.write_chunk_hashed(defs, head, columns, h),
            None => w.write_chunk(defs, head, columns),
        })?;
        Ok(ChunkPlaced {
            seq: self.seq,
            offset,
            len,
            unit,
        })
    }

    /// Cut to a new piece now, its head followed by the definitions `defs` holds of the tracks it carries
    /// ([TapeWriter::cut_on]). A cut refused before the piece ends keeps the piece being written. The new piece
    /// carries the last call's tracks first and keeps room for their records; a caller writing other tracks next
    /// names them with [TapeWriter::want] first.
    pub fn cut_now(&mut self, defs: &Definitions) -> Result<(), WriteError<T::Error>> {
        let seq = self
            .seq
            .checked_add(1)
            .ok_or(WriteError::Index(IndexError::Invalid(
                "piece seq past u64::MAX",
            )))?;
        // what may fail before the piece ends fails here, the writer kept
        if let Some(w) = self.writer.as_mut() {
            w.flush_deferred()?;
        }
        let unneeded = self.rows_unneeded();
        if let Some(w) = self.writer.as_mut() {
            w.leave_out(unneeded);
        }
        let current = self.writer.take().ok_or(WriteError::Failed)?;
        let tape = self.tape_of(self.seq);
        let cut = match self.pieces {
            PieceTapes::Each => {
                let key = self.store.key_of(seq);
                current.cut_with(defs, &mut self.store, &key)
            }
            PieceTapes::One => current.cut_in_place(defs),
        };
        let (piece, mut next) = match cut {
            Ok(cut) => cut,
            Err(e) => {
                self.writer = e.writer.map(|w| *w);
                return Err(e.error);
            }
        };
        reserve_piece(&mut next, self.cut);
        note_written(&mut self.marks, &next);
        self.writer = Some(next);
        self.closed.push(ChainPiece { tape, piece });
        // the cut's close is synced, and holds the rows of the pieces that waited for it
        self.deletable.append(&mut self.waiting);
        self.seq = seq;
        self.started = self.writer.as_ref().and_then(|w| w.clock().now());
        Ok(())
    }

    /// The ended tracks whose rows no piece of the chain needs any more: every piece in the store, also one removed
    /// whose delete isn't done, proves it ([marks](super::marks)). A tape nothing shows to be a piece of the chain
    /// ([Self::unproven]) proves nothing, so none goes while one lies there.
    fn rows_unneeded(&mut self) -> BTreeSet<TrackNum> {
        // forgotten once half are of pieces gone, so a chain of many pieces doesn't go through them at every cut
        let apart = [&self.left, &self.waiting, &self.deletable].map(Vec::len);
        let pieces = apart
            .iter()
            .fold(self.closed.len(), |n, m| n.saturating_add(*m));
        let pieces = pieces.saturating_add(self.handed_out.len());
        if self.marks.len() > pieces.saturating_mul(2).saturating_add(MARKS_SPARE) {
            let mut at_hand: BTreeSet<u64> = self.undeleted().into_iter().collect();
            at_hand.extend(self.closed.iter().filter_map(seq_of));
            at_hand.insert(self.seq);
            self.marks.retain(&at_hand);
        }
        let Some(w) = self.writer.as_ref() else {
            return BTreeSet::new();
        };
        if !w.head_rows().iter().any(|t| t.ended) || !self.unproven.is_empty() {
            return BTreeSet::new();
        }
        let handed_out = self.handed_out.iter().map(|seq| (Some(*seq), None));
        let listed = [&self.left, &self.waiting, &self.deletable, &self.closed]
            .into_iter()
            .flatten()
            .map(|c| (seq_of(c), Some(c.piece.tracks.as_slice())));
        self.marks.unneeded(w.head_rows(), handed_out.chain(listed))
    }

    /// End the tracks `tracks`, each an id and an owner, for good ([TapeWriter::end_tracks]); gives how many it ended.
    ///
    /// The next cut marks their rows. A later cut leaves a row out once every piece still in the store either marks the
    /// track ended in its own head or doesn't list it, so a chain whose old pieces are deleted gets shorter heads. Any
    /// doubt keeps the row. A chain that deletes nothing keeps its rows. Delete pieces by [Self::remove] or
    /// [Self::name_removed]: one deleted behind the chain's back counts as kept until a resume.
    pub fn end_tracks(
        &mut self,
        tracks: &[(crate::TrackId, OwnerId)],
    ) -> Result<usize, WriteError<T::Error>> {
        self.writer()?.end_tracks(tracks)
    }

    /// Run `call` on the chain, what it writes in the piece counted as the piece's carry
    /// ([TapeWriter::carried_bytes]), not as its data: items a caller puts again in every piece, which
    /// [CutPolicy::bytes] then leaves out as it leaves out the definitions and state a cut carries. Nothing is counted
    /// when `call` cuts.
    ///
    /// The caller bounds what `call` writes: each piece grows by it past the budget. The writer's caps hold for it
    /// as for any write ([IndexPolicy::state_entries_max](crate::index::IndexPolicy::state_entries_max)), but no cap
    /// of its own. A `TapeMux` carries at most its `HELD_ITEMS_MAX` items of `HELD_ITEM_BYTES_MAX` bytes so.
    pub fn as_carry<R>(&mut self, call: impl FnOnce(&mut Self) -> R) -> R {
        let seq = self.seq;
        let before = self
            .writer
            .as_ref()
            .map(|w| (w.closed_bytes(), w.carried_bytes()));
        let r = call(self);
        if let (Some((before, carried)), Some(w)) = (before, self.writer.as_mut())
            && self.seq == seq
        {
            // what the call wrote, less what the writer counted as carry already (the piece head's run)
            let counted = w.carried_bytes().saturating_sub(carried);
            w.add_carried(
                w.closed_bytes()
                    .saturating_sub(before)
                    .saturating_sub(counted),
            );
        }
        r
    }

    /// Remove the closed pieces of sequence numbers `seqs` from the store, on purpose, so that the chain still reads
    /// and resumes, also after a crash part way.
    ///
    /// A piece after one that stays is named first ([TapeWriter::record_holes]) in the piece being written, one row for
    /// each run of pieces, with the holes the removed pieces named; that piece is then closed and synced, and goes on after
    /// its close ([TapeWriter::close_and_go_on]). Only then are the pieces taken out of the store, oldest first
    /// ([PieceStore::remove]); when the piece being written becomes the lowest, it is synced first. While it holds its
    /// carry alone, which a crash would take, it is closed so too. A piece that a writer up to 0.35.0 closed without its
    /// carry leaves the state and keys in force to the pieces before it: the chain then first cuts to a new piece that
    /// carries them, and [Self::seq] is one higher after the call. The pieces before
    /// every piece that stays need no row: the chain reads as cut at its
    /// head ([ChainReport::head_cut](super::ChainReport::head_cut)), as after retention. In a chain in one tape
    /// ([PieceTapes::One]) only those go, as the front of the tape ([PieceStore::drop_front]).
    ///
    /// Refused ([crate::InputError::Removed]) before anything is written: pieces that hold the only copy of the state of
    /// a track, as neither its carry nor a new one can be put
    /// ([RemovedRefusal::OnlyCopy](crate::writer::RemovedRefusal::OnlyCopy)); a piece that is not a closed piece of the
    /// chain at hand ([RemovedRefusal::NotAtHand](crate::writer::RemovedRefusal::NotAtHand)), the piece being written
    /// among them; a piece inside a tape of several after one that stays
    /// ([RemovedRefusal::InTape](crate::writer::RemovedRefusal::InTape)); more holes than a close names
    /// ([RemovedRefusal::TooMany](crate::writer::RemovedRefusal::TooMany), see [Self::holes]).
    ///
    /// A close that fails leaves the chain failed ([WriteError::Failed] from then on), as a failed cut does, with no
    /// piece removed: the piece reads as a crash left it, and a resume goes on from there.
    ///
    /// A store that fails to take a piece out (a delete refused) leaves the chain writing: the answer names that piece
    /// and those after it as [PiecesLeft], with the store's error, and they are no longer [Self::closed] but
    /// [Self::left]. Every later removal, one of no pieces too, takes them out first, oldest first; a piece left may be
    /// named again and is taken out so, without a second row. A resume finds a piece left that a row names, and walks
    /// over it as over a hole; a piece left before every piece that stays has no row, and reads as closed again.
    pub fn remove(&mut self, seqs: &[u64]) -> Result<Option<LeftIn<T>>, WriteError<T::Error>> {
        let Asked { gone, again } = self.at_hand(seqs)?;
        let unsaved = self
            .waiting
            .iter()
            .any(|c| seq_of(c).is_some_and(|s| again.contains(&s)));
        // pieces left, whose rows a crash cut off and a resume took over
        let left_unsaved = !self.left.is_empty() && self.writer()?.has_unclosed_removed();
        if !gone.is_empty() || unsaved || left_unsaved {
            let ends = self.name(&gone)?;
            self.save_names(ends)?;
        }
        // a piece named before goes with every earlier one named: one of them left behind would have a gap after it, or
        // be linked to no row
        let last = again.last().copied();
        let asked = |c: &mut ChainPiece<T::Key>| {
            seq_of(c).is_some_and(|s| gone.contains(&s) || last.is_some_and(|last| s <= last))
        };
        self.left.extend(self.deletable.extract_if(.., asked));
        self.left.sort_by_key(seq_of);
        let left = self.take_out();
        self.settle_holes();
        Ok(left)
    }

    /// Name the closed pieces `seqs` as removed in the piece being written, and write nothing now: the close of the
    /// next cut holds the rows. Once it is on the disk, [Self::take_deletable] gives the pieces to delete, on this
    /// thread or another.
    ///
    /// [Self::remove] costs a close and two syncs of its own; this costs the rows in a close that comes anyway. Until
    /// that close a crash leaves the chain as it was, with every piece: name them again after a resume. A
    /// [Self::remove] meanwhile closes the piece, and the pieces named are given out then. Closing the chain gives none
    /// out: a resume finds them ([Self::left]).
    ///
    /// Refused as [Self::remove] is, and for every piece of a chain in one tape
    /// ([RemovedRefusal::InTape](crate::writer::RemovedRefusal::InTape)): it has no piece to delete alone. A piece
    /// named before is passed over.
    pub fn name_removed(&mut self, seqs: &[u64]) -> Result<(), WriteError<T::Error>> {
        use crate::writer::{InputError, RemovedRefusal};
        let Asked { gone, .. } = self.at_hand(seqs)?;
        if self.pieces == PieceTapes::One
            && let Some(&seq) = gone.first()
        {
            return Err(WriteError::Input(InputError::Removed(
                RemovedRefusal::InTape { seq },
            )));
        }
        if !gone.is_empty() {
            self.name(&gone)?;
        }
        Ok(())
    }

    /// The pieces named as removed whose rows are on the disk and which were not given out yet, to delete; None when
    /// there are none. A cut after [Self::name_removed] makes some.
    ///
    /// Hand what comes of it back with [Self::deleted]. Until then the pieces keep rows of their own, so that a resume
    /// after a crash knows them.
    pub fn take_deletable(&mut self) -> Option<Deletable<T::Key>> {
        if self.deletable.is_empty() {
            return None;
        }
        let mut pieces = core::mem::take(&mut self.deletable);
        pieces.sort_by_key(seq_of);
        self.handed_out.extend(pieces.iter().filter_map(seq_of));
        Some(Deletable { pieces })
    }

    /// Take back what came of a [Deletable] of this chain. The holes of the pieces gone may now be joined with those
    /// they touch; the pieces whose delete failed are [Self::left], and the next [Self::remove] tries them again.
    pub fn deleted<E>(&mut self, deleted: Deleted<T::Key, E>) {
        for seq in &deleted.gone {
            self.handed_out.remove(seq);
        }
        for c in deleted.left.into_iter().flat_map(|l| l.pieces) {
            if seq_of(&c).is_some_and(|seq| self.handed_out.remove(&seq)) {
                self.left.push(c);
            }
        }
        self.left.sort_by_key(seq_of);
        self.settle_holes();
    }

    /// The holes the removed pieces leave after the lowest piece at hand, ascending; two that touch are one once their
    /// pieces are deleted.
    ///
    /// A chain takes at most [REMOVED_HOLES_MAX](crate::REMOVED_HOLES_MAX) of them. A removal that would make more is
    /// refused ([RemovedRefusal::TooMany](crate::writer::RemovedRefusal::TooMany)), so watch the count of a chain that
    /// keeps pieces for a long time. Removing a kept piece between two holes makes one of them, and removing the
    /// oldest pieces drops the holes among them.
    pub fn holes(&self) -> &[RemovedHole] {
        self.holes.all()
    }

    /// The tapes a resume found inside a hole that nothing shows to be the pieces removed, ascending: no row names them
    /// by id and hash, and their links lead to no piece one names. A copy put back is one, or a damaged piece.
    ///
    /// They are no pieces of the chain and no damage of it, and [Self::remove] never deletes them.
    /// [Self::remove_unproven] does.
    pub fn unproven(&self) -> &[UnprovenPiece<T::Key>] {
        &self.unproven
    }

    /// Take the tapes `seqs` of [Self::unproven] out of the store; gives what was removed.
    ///
    /// Refused ([RemovedRefusal::NotAtHand](crate::writer::RemovedRefusal::NotAtHand)) with nothing removed for any other
    /// sequence number. A store that fails to take one out ends the call with its error; those removed before it are no
    /// longer listed, and the chain writes on.
    pub fn remove_unproven(
        &mut self,
        seqs: &[u64],
    ) -> Result<Vec<UnprovenPiece<T::Key>>, WriteError<T::Error>> {
        use crate::writer::{InputError, RemovedRefusal};
        let unknown = |seq: &&u64| !self.unproven.iter().any(|u| u.seq == **seq);
        if let Some(&seq) = seqs.iter().find(unknown) {
            return Err(WriteError::Input(InputError::Removed(
                RemovedRefusal::NotAtHand { seq },
            )));
        }
        let mut removed = Vec::new();
        while let Some(i) = self.unproven.iter().position(|u| seqs.contains(&u.seq)) {
            if let Some(u) = self.unproven.get(i) {
                self.store
                    .remove(&u.tape)
                    .map_err(sink_err("removing a tape found in a hole"))?;
            }
            removed.push(self.unproven.remove(i));
        }
        Ok(removed)
    }

    /// The pieces `seqs`: those still closed pieces of the chain, and those removed before whose tapes this chain has
    /// yet to delete. Any other is refused.
    fn at_hand(&self, seqs: &[u64]) -> Result<Asked, WriteError<T::Error>> {
        use crate::writer::{InputError, RemovedRefusal};
        let all = |pieces: &[ChainPiece<T::Key>]| -> BTreeSet<u64> {
            pieces.iter().filter_map(seq_of).collect()
        };
        let closed = all(&self.closed);
        let mut named = all(&self.left);
        named.append(&mut all(&self.waiting));
        named.append(&mut all(&self.deletable));
        let mut asked = Asked::default();
        for &seq in seqs {
            if named.contains(&seq) {
                asked.again.insert(seq);
            } else if closed.contains(&seq) {
                asked.gone.insert(seq);
            } else {
                return Err(WriteError::Input(InputError::Removed(
                    RemovedRefusal::NotAtHand { seq },
                )));
            }
        }
        Ok(asked)
    }

    /// The pieces removed whose tapes are still in the store, oldest first: a removal whose delete failed left them
    /// ([PiecesLeft]), or a resume found them named as removed. The next [Self::remove] takes them out.
    pub fn left(&self) -> &[ChainPiece<T::Key>] {
        &self.left
    }

    /// Take the closed pieces `gone` off the chain and name them in the piece being written where a row is due; they
    /// wait in [Self::waiting] for a synced close. Whether the piece must be closed for its carry's sake before any
    /// piece before it is deleted.
    fn name(&mut self, gone: &BTreeSet<u64>) -> Result<bool, WriteError<T::Error>> {
        use crate::writer::{InputError, RemovedRefusal};
        let refuse = |why| Err(WriteError::Input(InputError::Removed(why)));
        let is_gone = |c: &ChainPiece<T::Key>| seq_of(c).is_some_and(|s| gone.contains(&s));
        // the pieces that stay, ascending: those before the lowest of them go as a head cut
        let mut staying: Vec<u64> = self
            .closed
            .iter()
            .filter(|c| !is_gone(c))
            .filter_map(seq_of)
            .collect();
        staying.push(self.seq);
        let mut lowest = staying.first().copied().unwrap_or(self.seq);
        if self.pieces == PieceTapes::Each {
            // a piece removed before whose tape may still be there: a crash with those after it deleted leaves a hole
            // behind it, so they need rows as behind a piece that stays
            lowest = self.undeleted().first().map_or(lowest, |s| lowest.min(*s));
        }
        if self.pieces == PieceTapes::One
            && let Some(&seq) = gone.iter().find(|&&s| s > lowest)
        {
            return refuse(RemovedRefusal::InTape { seq });
        }
        let removed: Vec<ChainPiece<T::Key>> =
            self.closed.iter().filter(|c| is_gone(c)).cloned().collect();
        let new = runs(removed.iter().filter(|c| seq_of(c) > Some(lowest)));
        // counted before anything is written, over the whole chain: with the holes that touch as the one they become
        let count = self.holes.count_with(&new);
        if !new.is_empty() && count > REMOVED_HOLES_MAX {
            let singles = self.holes.all().iter().chain(&new);
            let max = crate::piece::removed_max(&singles.copied().collect::<Vec<_>>());
            if count > max {
                return refuse(RemovedRefusal::TooMany { max });
            }
        }
        // the holes a removed piece names: named again, or they read as gaps
        let mut held: BTreeSet<u64> = BTreeSet::new();
        if self.pieces == PieceTapes::Each {
            for c in &removed {
                let Some(src) = self
                    .store
                    .closed(&c.tape)
                    .map_err(sink_err("opening a piece to remove"))?
                else {
                    continue;
                };
                let reader = TapeReader::open(&src).map_err(WriteError::Read)?;
                let rows = reader.pieces().first().map(|p| p.removed.as_slice());
                held.extend(rows.unwrap_or_default().iter().map(|r| r.first));
            }
        }
        // once pieces before the one written are gone, its carry may be the only copy of the state and keys in force: a
        // carry lost is put again, and a close ends the carry's run, which a resume would drop unfinished
        let mended = self.mend_carry()?;
        // the holes this piece names already may have grown: named whole again, one row each
        held.extend(self.writer()?.removed().iter().map(|r| r.first));
        let mut rows: BTreeMap<u64, RemovedHole> = held
            .iter()
            .filter_map(|seq| self.holes.holding(*seq))
            // the pieces taken off now are there until they are deleted: a hole after one of them needs its row too
            .filter(|h| h.first > gone.first().map_or(lowest, |s| lowest.min(*s)))
            .chain(&new)
            .map(|h| (h.first, *h))
            .collect();
        for h in rows.values() {
            let from = staying.partition_point(|seq| *seq < h.first);
            // a row over a piece that stays would have a later resume take it for one removed
            assert!(
                staying.get(from).is_none_or(|seq| *seq > h.last),
                "a hole of removed pieces holds no piece that stays"
            );
        }
        let w = self.writer()?;
        for r in w.removed() {
            if rows.get(&r.first) == Some(r) {
                rows.remove(&r.first);
            }
        }
        w.record_holes(&rows.into_values().collect::<Vec<_>>())?;
        self.holes.add(&new);
        self.closed.retain(|c| !is_gone(c));
        self.waiting.extend(removed);
        self.settle_holes();
        Ok(mended || self.writer()?.may_lose_carry())
    }

    /// Join the holes that touch and whose pieces are deleted, and drop those before the lowest piece at hand.
    fn settle_holes(&mut self) {
        let at_hand = self.undeleted();
        let lowest = self.closed.first().and_then(seq_of).unwrap_or(self.seq);
        let lowest = at_hand.first().map_or(lowest, |s| lowest.min(*s));
        self.holes.settle(lowest, &at_hand);
    }

    /// The pieces removed whose tapes may still be in the store, ascending: left, named, or given out to delete.
    fn undeleted(&self) -> Vec<u64> {
        let mut seqs: Vec<u64> = [&self.left, &self.waiting, &self.deletable]
            .into_iter()
            .flatten()
            .filter_map(seq_of)
            .chain(self.handed_out.iter().copied())
            .collect();
        seqs.sort_unstable();
        seqs
    }

    /// Make the rows of the pieces named so far durable, so that their tapes may go: the piece being written is closed,
    /// synced, and goes on after its close. It is closed too when it `ends` its carry so. The pieces that waited are
    /// deletable then.
    fn save_names(&mut self, ends: bool) -> Result<(), WriteError<T::Error>> {
        if self.writer()?.has_unclosed_removed() || ends {
            let w = self.writer.take().ok_or(WriteError::Failed)?;
            let (mut w, _) = w.close_and_go_on()?;
            reserve_piece(&mut w, self.cut);
            self.writer = Some(w);
        } else if self.closed.is_empty() {
            // the piece written becomes the lowest: its head, which a cut wrote unsynced, must outlive the pieces
            // before it, or a crash leaves no piece to resume from
            self.writer()?.sync()?;
        }
        self.deletable.append(&mut self.waiting);
        Ok(())
    }

    /// Put the carry a crash took from the piece being written, when no call did, from the definitions of the piece
    /// before.
    fn put_lost_carry(&mut self) -> Result<(), WriteError<T::Error>> {
        if !self.writer()?.lacks_carry() {
            return Ok(());
        }
        match self.definitions_before()? {
            Some(defs) => self.writer()?.put_lost_carry(&defs),
            None => Ok(()),
        }
    }

    /// Give the piece written its carry when it lacks it: put again after a crash took it, or by a cut to a new piece
    /// when a writer up to 0.35.0 closed the piece without it. Whether it did either. Refused, nothing written, when
    /// the pieces before don't give what the carry held.
    fn mend_carry(&mut self) -> Result<bool, WriteError<T::Error>> {
        use crate::writer::{InputError, RemovedRefusal};
        let seq = self.seq;
        let unchecked = self.unchecked == Some(seq);
        let w = self.writer()?;
        let torn = w.lacks_carry();
        let lacking: Vec<TrackNum> = if torn {
            let rows = w.head_rows().iter().filter(|r| !r.not_carried);
            rows.map(|r| r.track_number).collect()
        } else if unchecked {
            w.closed_without_carry()?
        } else {
            Vec::new()
        };
        if lacking.is_empty() {
            self.unchecked = None;
            return Ok(false);
        }
        let before = self.definitions_before()?;
        let before_read = before.is_some();
        let w = self.writer()?;
        let mut defs = before.unwrap_or_default();
        let own = w.definitions_held()?;
        let own_read = take_all(&mut defs, &own);
        let defined =
            |r: &TrackStart| defs.track_identity(r.track_number) == Some((r.track_id, r.owner.0));
        let (known, undefined): (Vec<TrackStart>, Vec<TrackStart>) = (w.head_rows().iter())
            .filter(|r| lacking.contains(&r.track_number))
            .partition(|r| defined(r));
        // a track that readable pieces don't define is one the application left out: no cut carries it
        let unread = undefined.first().map(|r| r.track_number);
        let lost = match unread.filter(|_| !before_read || !own_read) {
            None => w.keys_lost(&defs, &lacking),
            track => track,
        };
        if let Some(track) = lost {
            let why = RemovedRefusal::OnlyCopy { seq, track };
            return Err(WriteError::Input(InputError::Removed(why)));
        }
        if torn {
            w.put_lost_carry(&defs)?;
        } else if !known.is_empty() {
            self.cut_now(&defs)?;
        }
        self.unchecked = None;
        Ok(torn || !known.is_empty())
    }

    /// The definitions of the pieces before the one written, back to the last that holds its carry. Of tapes of their
    /// own they are read here, so a resume reads no definition for it. None when they don't read.
    fn definitions_before(&self) -> Result<Option<Definitions>, WriteError<T::Error>> {
        if self.pieces == PieceTapes::One {
            return Ok(self.before.clone());
        }
        let mut found = Vec::new();
        for done in self.closed.iter().rev() {
            let src = self
                .store
                .closed(&done.tape)
                .map_err(sink_err("opening a closed piece"))?;
            let Some(src) = src else {
                return Ok(None);
            };
            let reader = TapeReader::open(&src).map_err(WriteError::Read)?;
            if !definitions_back(&reader, 0, &mut found)? {
                break;
            }
        }
        Ok(merged(&found))
    }

    /// Take the pieces [Self::left] out of the store, oldest first, up to the first the store fails to take: it and
    /// those after it stay left, and are named with the store's error. In a chain in one tape they go as its front.
    fn take_out(&mut self) -> Option<LeftIn<T>> {
        let left = core::mem::take(&mut self.left);
        let error = match self.pieces {
            PieceTapes::Each => {
                let mut rest = left.into_iter();
                loop {
                    let c = rest.next()?;
                    if let Err(e) = self.store.remove(&c.tape) {
                        self.left = core::iter::once(c).chain(rest).collect();
                        break e;
                    }
                }
            }
            PieceTapes::One => {
                let to = left
                    .iter()
                    .map(|c| c.piece.start.saturating_add(c.piece.len))
                    .max()?;
                let tape = self.store.key_of(0);
                match self.store.drop_front(&tape, to) {
                    Ok(_) => return None,
                    Err(e) => {
                        self.left = left;
                        e
                    }
                }
            }
        };
        Some(PiecesLeft {
            pieces: self.left.clone(),
            error,
        })
    }

    /// Close the last piece ([CloseReason::Closed]); every piece of the chain.
    pub fn close(self) -> Result<Vec<ChainPiece<T::Key>>, WriteError<T::Error>> {
        self.close_as(CloseReason::Closed)
    }

    /// Close the last piece for `reason`; every piece of the chain.
    pub fn close_as(
        mut self,
        reason: CloseReason,
    ) -> Result<Vec<ChainPiece<T::Key>>, WriteError<T::Error>> {
        if let Some(w) = self.writer.as_mut() {
            w.flush_deferred()?;
        }
        self.put_lost_carry()?;
        let tape = self.tape_of(self.seq);
        let piece = self
            .writer
            .take()
            .ok_or(WriteError::Failed)?
            .close_as(reason)?;
        self.closed.push(ChainPiece { tape, piece });
        Ok(self.closed)
    }
}

/// The pieces gone whose marks a chain keeps at least before it forgets them.
const MARKS_SPARE: usize = 64;

/// Note what the head of the piece `w` writes says of ended tracks.
fn note_written<S: TapeSink>(marks: &mut Marks, w: &TapeWriter<S>) {
    if let Some(head) = w.piece_head() {
        marks.note(head, w.head_rows(), false);
    }
}

/// Note what the heads of the closed pieces `closed`, each read from its tape, say of ended tracks.
fn note_read<K>(marks: &mut Marks, closed: &[Done<K>]) {
    for (c, last) in closed {
        marks.note(&last.head, &c.piece.tracks, last.rows_lost || last.unlisted);
    }
}

/// The head of the first piece of chain `chain` of `owner`, of level `integrity`.
fn first_head(owner: OwnerId, chain: u64, integrity: crate::Integrity) -> PieceHead {
    PieceHead {
        ident: PieceIdent {
            id: PieceId::first_of(&owner, chain),
            owner,
            seq: 0,
        },
        prev: None,
        prev_session: SessionTag::NONE,
        integrity,
        unlisted_keys_unknown: false,
    }
}

/// The piece after the closed piece `done`, continued, as its cut would have started it.
fn next_piece<E>(done: &Closed, last: &LastPiece) -> Result<NextPiece, WriteError<E>> {
    // a keyed track whose keys the piece before holds whole is carried whole, as the cut would have
    let tracks = last
        .next_tracks
        .iter()
        .map(|t| TrackStart {
            not_carried: t.ended,
            keys_carried: !t.ended
                && last
                    .kept
                    .keys(t.track_number, (t.track_id, t.owner))
                    .is_some_and(|k| k.complete),
            ..*t
        })
        .collect();
    let mut next = NextPiece::after(
        &last.head,
        done,
        (tracks, last.ended.clone(), last.unlisted),
        last.session,
        last.next_seq,
    )?;
    next.kept = last.kept.clone();
    Ok(next)
}

/// What a resume of a chain of a tape per piece finds before it writes: the closed pieces from the lowest there, the
/// holes between them, and the last piece.
struct Walk<K> {
    closed: Vec<Done<K>>,
    /// Pieces missing between those at hand: (from, to, how many closed pieces come before them)
    gaps: Vec<(u64, u64, usize)>,
    /// Pieces cut whole that a crash left unmarked ([TapeSink::close]) or with torn bytes after their tail: read as
    /// closed, made so ([TapeWriter::resume_on] gives [ResumeError::Continued]) once the holes hold
    repair: Vec<K>,
    /// The last piece's seq: the one to resume, or the one to start
    seq: u64,
    /// The last piece, as a reader finds it; None when there is none and it is to be started
    last_seen: Option<Seen>,
    /// The numbers of the pieces read, the last one's up to its last close
    numbers: ChainNumbers,
}

/// A piece the resume goes on in, read before it is touched: its head and the holes its close in force names.
#[derive(Default)]
struct Seen {
    /// None when the head doesn't read: cut off inside it, or damaged
    head: Option<PieceHead>,
    removed: Vec<RemovedHole>,
}

/// The runs of pieces next to each other in `pieces`, ascending, a hole each.
fn runs<'c, K: 'c>(pieces: impl Iterator<Item = &'c ChainPiece<K>>) -> Vec<RemovedHole> {
    let mut out: Vec<RemovedHole> = Vec::new();
    for c in pieces {
        let Some(ident) = c.piece.ident else {
            continue;
        };
        let one = RemovedHole {
            first: ident.seq,
            last: ident.seq,
            first_id: ident.id,
            last_id: ident.id,
            last_hash: c.piece.hash,
        };
        match out.last_mut() {
            Some(run) if run.last.checked_add(1) == Some(ident.seq) => {
                run.last = one.last;
                run.last_id = one.last_id;
                run.last_hash = one.last_hash;
            }
            _ => out.push(one),
        }
    }
    out
}

/// The holes the closes the walk read name.
fn holes_named<K>(walk: &Walk<K>) -> Holes {
    let closed = walk.closed.iter().flat_map(|(_, l)| &l.removed);
    Holes::of(closed.chain(walk.last_seen.iter().flat_map(|s| &s.removed)))
}

/// The holes of the chain the walk read, past its lowest piece or the lowest of `left`, ascending: those still there. A
/// row that names a piece of the chain names no hole.
fn chain_holes<K>(walk: &Walk<K>, left: &[ChainPiece<K>]) -> ChainHoles {
    let mut staying: Vec<u64> = walk.closed.iter().filter_map(|(c, _)| seq_of(c)).collect();
    staying.push(walk.seq);
    let lowest = staying.first().copied().unwrap_or(walk.seq);
    let lowest = left
        .first()
        .and_then(seq_of)
        .map_or(lowest, |s| lowest.min(s));
    let apart = |h: &&RemovedHole| {
        let from = staying.partition_point(|seq| *seq < h.first);
        staying.get(from).is_none_or(|seq| *seq > h.last)
    };
    let rows = holes_named(walk).to_name(|_, _| 0);
    ChainHoles::read(&Holes::of(rows.iter().filter(apart)), lowest)
}

/// [walk_each] over the pieces of the chain alone, and the tapes at hand inside a hole the closes name. The walk goes
/// over those as if they were deleted, so the chain resumes as it would without them.
///
/// A piece is one of the removed, left by a crash or a failed delete, when its row or its links show it
/// ([Holes::place]). Any other in a hole is unproven, whatever it holds.
fn walk_over_left<T: PieceStore>(store: &mut T) -> Result<WalkLeft<T::Key>, WriteError<T::Error>> {
    let walk = walk_each(store, &BTreeSet::new());
    // a walk that reads every piece there and meets none in a hole is the chain
    if let Ok(w) = &walk {
        let holes = holes_named(w);
        let in_hole = w
            .closed
            .iter()
            .filter_map(|(c, _)| seq_of(c))
            .any(|seq| holes.holds(seq));
        let is_all = match w.seq.checked_add(1).filter(|_| w.last_seen.is_some()) {
            Some(after) => store
                .first_from(after)
                .map_err(sink_err("finding a piece after the last"))?
                .is_none(),
            None => true,
        };
        if is_all && !in_hole {
            return walk.map(WalkLeft::whole);
        }
    }
    let found = look_at_each(store)?;
    let holes = Holes::of(found.iter().flat_map(|f| &f.removed));
    let at_hand: Vec<AtHand> = found.iter().map(|f| f.at_hand).collect();
    let mut skip = BTreeSet::new();
    let mut left = Vec::new();
    let mut unproven = Vec::new();
    let mut marks = Marks::default();
    for (f, place) in found.iter().zip(holes.place(&at_hand)) {
        let seq = f.at_hand.seq;
        let tape = store.key_of(seq);
        match place {
            Place::Kept => continue,
            Place::Left => {
                let src = store
                    .closed(&tape)
                    .map_err(sink_err("opening a piece left"))?
                    .ok_or(WriteError::Index(IndexError::Invalid(
                        "a piece left in a hole is gone",
                    )))?;
                let reader = TapeReader::open(&src).map_err(WriteError::Read)?;
                let (piece, last) = read_closed_at(&reader, 0)?;
                let done = (ChainPiece { tape, piece }, last);
                note_read(&mut marks, core::slice::from_ref(&done));
                left.push(done.0);
            }
            Place::Unproven => unproven.push(UnprovenPiece {
                tape,
                seq,
                bytes: Bytes::new(f.bytes),
            }),
        }
        skip.insert(seq);
    }
    if skip.is_empty() {
        return walk.map(WalkLeft::whole);
    }
    Ok(WalkLeft {
        walk: walk_each(store, &skip)?,
        left,
        unproven,
        marks,
    })
}

/// A tape of the store, as far as its place in the holes needs it ([look_at_each]).
struct Found {
    at_hand: AtHand,
    removed: Vec<RemovedHole>,
    bytes: u64,
}

impl Found {
    /// The tape of piece `seq` in `src`: one whose piece doesn't read, or is another one, links to nothing.
    fn read<B: ByteSource>(seq: u64, src: &B) -> Result<Self, WriteError<B::Error>> {
        let bytes = src
            .size()
            .map_err(crate::sink::sink_err("reading a piece's length"))?;
        let nothing = Self {
            at_hand: AtHand {
                seq,
                id: PieceId::NONE,
                prev: None,
                end: None,
            },
            removed: Vec::new(),
            bytes,
        };
        let summary = TapeReader::open(src).and_then(|r| r.summary(0));
        let s = match summary {
            Ok(Some(s)) if s.ident.seq == seq => s,
            Err(ReadError::Source(error)) => {
                return Err(WriteError::Read(ReadError::Source(error)));
            }
            _ => return Ok(nothing),
        };
        let end = s.end.filter(|_| !s.unclosed);
        Ok(Self {
            at_hand: AtHand {
                seq,
                id: s.ident.id,
                prev: s.prev,
                end: end.and_then(|(_, hash, next): (_, ContentHash, _)| Some((hash, next?))),
            },
            removed: s.removed,
            bytes,
        })
    }
}

/// Every tape of the store with a piece of its own, ascending by sequence number, whatever it holds.
fn look_at_each<T: PieceStore>(store: &mut T) -> Result<Vec<Found>, WriteError<T::Error>> {
    let mut found = Vec::new();
    let mut from = Some(0);
    while let Some(at) = from {
        let Some(seq) = store
            .first_from(at)
            .map_err(sink_err("finding the next piece"))?
        else {
            break;
        };
        let key = store.key_of(seq);
        let closed = store
            .closed(&key)
            .map_err(sink_err("opening a closed piece"))?;
        if let Some(src) = closed {
            found.push(Found::read(seq, &src)?);
        } else if let Some(sink) = store
            .reopen(&key)
            .map_err(sink_err("reopening an unclosed piece"))?
        {
            found.push(Found::read(seq, &SinkSource(&sink))?);
        }
        from = seq.checked_add(1);
    }
    Ok(found)
}

/// The lowest sequence number from `from` on whose piece has a tape of its own, past those of `skip`; `what` names
/// the search in a store's error.
fn first_past<T: PieceStore>(
    store: &T,
    (from, skip): (u64, &BTreeSet<u64>),
    what: &'static str,
) -> Result<Option<u64>, WriteError<T::Error>> {
    let mut at = from;
    loop {
        match store.first_from(at).map_err(sink_err(what))? {
            Some(seq) if skip.contains(&seq) => at = seq.checked_add(1).ok_or_else(too_many)?,
            found => return Ok(found),
        }
    }
}

/// A walk of a chain's pieces and the tapes in its holes that it walked over ([walk_over_left]).
struct WalkLeft<K> {
    walk: Walk<K>,
    /// Pieces removed whose delete is not done, ascending
    left: Vec<ChainPiece<K>>,
    unproven: Vec<UnprovenPiece<K>>,
    /// What the heads of `left` say of ended tracks
    marks: Marks,
}

impl<K> WalkLeft<K> {
    /// A walk that met no tape in a hole.
    fn whole(walk: Walk<K>) -> Self {
        Self {
            walk,
            left: Vec::new(),
            unproven: Vec::new(),
            marks: Marks::default(),
        }
    }
}

/// Read the pieces of a chain of a tape per piece from the lowest there, writing nothing ([PieceChain::resume_on]).
/// The pieces of `skip` are read as missing.
fn walk_each<T: PieceStore>(
    store: &mut T,
    skip: &BTreeSet<u64>,
) -> Result<Walk<T::Key>, WriteError<T::Error>> {
    let mut walk = Walk {
        closed: Vec::new(),
        gaps: Vec::new(),
        repair: Vec::new(),
        seq: 0,
        last_seen: None,
        numbers: ChainNumbers::default(),
    };
    // a head cut starts the chain at hand: the lowest piece there
    walk.seq = first_past(store, (0, skip), "finding the lowest piece")?
        .ok_or(WriteError::Resume(ResumeError::NoPiece))?;
    loop {
        let key = store.key_of(walk.seq);
        let named = if skip.contains(&walk.seq) {
            None
        } else {
            store
                .closed(&key)
                .map_err(sink_err("opening a closed piece"))?
        };
        // keys and items after a piece missing before this one can't go on from those before the gap
        let before = match walk.gaps.last() {
            Some(g) if g.1 == walk.seq => &[],
            _ => walk.closed.as_slice(),
        };
        // a piece the chain goes on from: cut, closed by its last close record
        let (cut, seen) = match &named {
            Some(src) => {
                let cut = cut_piece(src, before, &mut walk.numbers)?;
                if cut.as_ref().is_some_and(|c| c.torn) {
                    walk.repair.push(key.clone());
                }
                let seen = seen_in(src, cut.is_none().then_some(&mut walk.numbers))?;
                (cut, Some(seen))
            }
            None if skip.contains(&walk.seq) => (None, None),
            // a store that marks pieces closed may hold one a crash left unmarked: read through its sink
            None => match store
                .reopen(&key)
                .map_err(sink_err("reopening the last piece"))?
            {
                Some(sink) => {
                    let src = SinkSource(&sink);
                    let cut = cut_piece(&src, before, &mut walk.numbers)?;
                    if cut.is_some() {
                        walk.repair.push(key.clone());
                    }
                    let seen = seen_in(&src, cut.is_none().then_some(&mut walk.numbers))?;
                    (cut, Some(seen))
                }
                None => (None, None),
            },
        };
        match (cut, seen) {
            (Some(CutPiece { piece, last, .. }), _) => {
                walk.closed.push((ChainPiece { tape: key, piece }, last));
                walk.seq = walk.seq.checked_add(1).ok_or_else(too_many)?;
            }
            (None, Some(seen)) => {
                walk.last_seen = Some(seen);
                return Ok(walk);
            }
            // the end of the chain, or pieces missing before later ones
            (None, None) => {
                let after = walk.seq.checked_add(1).ok_or_else(too_many)?;
                match first_past(store, (after, skip), "finding the next piece")? {
                    None => return Ok(walk),
                    Some(next) => {
                        walk.gaps.push((walk.seq, next, walk.closed.len()));
                        walk.seq = next;
                    }
                }
            }
        }
    }
}

/// The head and the removed pieces of the piece in `src`, as a reader finds them; a head the reader doesn't take (cut
/// off or damaged) is None. A reader's refusal of the bytes is kept. Into `numbers`, when given, the piece's numbers
/// up to its last close: its resume reads only what follows it.
fn seen_in<B: ByteSource>(
    src: &B,
    numbers: Option<&mut ChainNumbers>,
) -> Result<Seen, WriteError<B::Error>> {
    let reader = TapeReader::open(src).map_err(WriteError::Read)?;
    if let Some(numbers) = numbers {
        numbers.take(&reader, 0)?;
    }
    let Some(p) = reader.pieces().first() else {
        return Ok(Seen::default());
    };
    let head = reader.head(0).map_err(WriteError::Read)?;
    Ok(Seen {
        head: head.head.as_ref().map(|(h, _)| *h),
        removed: p.removed.clone(),
    })
}

/// Refuse each gap of `gaps` (pieces `from..to` missing after the first `before` pieces of `closed`) that the closes at
/// hand don't name as removed on purpose, as [check_chain](super::check_chain) links over them
/// ([ChainLink::Removed](super::ChainLink::Removed)): every missing piece named, agreed; the cut before the gap names
/// the first one's id; the head after it names the last one's hash and id. The piece after the last gap is `last`, the
/// piece to resume, when no closed piece comes after it.
fn check_gaps<K, E>(
    closed: &[Done<K>],
    last: Option<&Seen>,
    gaps: &[(u64, u64, usize)],
) -> Result<(), WriteError<E>> {
    if gaps.is_empty() {
        return Ok(());
    }
    let resumed: &[RemovedHole] = last.map_or(&[], |s| &s.removed);
    let removed = Holes::of(closed.iter().flat_map(|(_, l)| &l.removed).chain(resumed));
    for &(from, to, before) in gaps {
        let gap = WriteError::Resume(ResumeError::Gap { from, to });
        let Some(ends) = to.checked_sub(1).and_then(|last| removed.ends(from, last)) else {
            return Err(gap);
        };
        let cut = before
            .checked_sub(1)
            .and_then(|i| closed.get(i))
            .and_then(|(done, _)| done.piece.next);
        let head = match (closed.get(before), last) {
            (Some((_, l)), _) => Some(l.head.prev),
            (None, Some(s)) => match s.head {
                Some(h) => Some(h.prev),
                // cut off inside its head: the piece before it is gone, so it can't start again
                None => return Err(WriteError::Resume(ResumeError::HeadLost { seq: Some(to) })),
            },
            (None, None) => None,
        };
        // no piece on either side lies in a hole: the walk went over those
        if !ends.follows(cut, false) || !ends.leads_to(head.flatten(), false) {
            return Err(gap);
        }
    }
    Ok(())
}

fn too_many<E>() -> WriteError<E> {
    WriteError::Index(IndexError::Invalid("piece seq past u64::MAX"))
}

/// The closed pieces at the start of the tape `key` in `sink`, in order, read from their tails: every piece but
/// an unclosed last one. A piece without its end before another is refused. With them the numbers of every piece,
/// an unclosed last one's up to its last close, and the definitions of the last closed piece when the piece after it
/// lacks the carry of its cut.
fn closed_in<S: TapeSink, K: Clone>(
    sink: &S,
    key: &K,
) -> Result<ClosedIn<K>, WriteError<S::Error>> {
    let src = SinkSource(sink);
    let reader = TapeReader::open(&src).map_err(WriteError::Read)?;
    let pieces = reader.pieces();
    let done = pieces.iter().take_while(|p| p.is_closed()).count();
    if done.saturating_add(1) < pieces.len() {
        return Err(WriteError::Index(IndexError::Invalid(
            "an unclosed piece before the last one in a file of pieces",
        )));
    }
    let mut numbers = ChainNumbers::default();
    let mut closed = Vec::new();
    for i in 0..done {
        let (piece, mut last) = read_closed_at(&reader, i)?;
        kept_over(&closed, &mut last, &reader, i)?;
        numbers.take(&reader, i)?;
        let tape = key.clone();
        closed.push((ChainPiece { tape, piece }, last));
    }
    let carried = |i| {
        reader
            .tracks_not_carried(i)
            .map(|t| t.is_empty())
            .map_err(WriteError::Read)
    };
    let (written, lacks_carry) = if done < pieces.len() {
        // an unclosed last piece written on after a close: its resume reads only what follows that close
        numbers.take(&reader, done)?;
        let torn = reader.head(done).map_err(WriteError::Read)?.head.is_none()
            || reader.is_head_alone(done).map_err(WriteError::Read)?
            || !carried(done)?;
        (done, torn)
    } else if closed.last().is_some_and(|(_, last)| last.continued) {
        (done, true)
    } else {
        // the last piece is written on after its close
        let last = done.saturating_sub(1);
        (last, done > 0 && !carried(last)?)
    };
    let mut found = Vec::new();
    let mut back = (0..written).rev().filter(|_| lacks_carry);
    while let Some(i) = back.next()
        && definitions_back(&reader, i, &mut found)?
    {}
    let before = merged(&found);
    Ok((closed, numbers, before))
}

/// Add the definitions piece `i` of `reader` holds at its end to `found`, None when they don't read. Whether those of the
/// piece before it are needed too: the piece lacks its own carry.
fn definitions_back<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    found: &mut Vec<Option<DefinitionsAt>>,
) -> Result<bool, WriteError<B::Error>> {
    found.push(match reader.definitions_at(i, u64::MAX) {
        Ok(d) => Some(d),
        Err(e @ ReadError::Source(_)) => return Err(WriteError::Read(e)),
        Err(_) => None,
    });
    let lacking = reader.tracks_not_carried(i).map_err(WriteError::Read)?;
    Ok(!lacking.is_empty())
}

/// The definitions `found` of pieces in a row, newest first, each over those of the pieces before it. None without
/// one, or when one doesn't read or isn't a batch a writer may hold.
fn merged(found: &[Option<DefinitionsAt>]) -> Option<Definitions> {
    let mut defs = Definitions::new();
    let all = found
        .iter()
        .rev()
        .all(|d| d.as_ref().is_some_and(|d| take_all(&mut defs, d)));
    (all && !found.is_empty()).then_some(defs)
}

/// Take the definitions `found` into `defs`; false, and nothing taken, when they aren't a batch a writer may hold.
fn take_all(defs: &mut Definitions, found: &DefinitionsAt) -> bool {
    let items = found.items.values().map(|s| s.item.as_slice());
    defs.take_items(items).is_ok()
}

/// The keys and plain items `last` keeps over those of the piece before it, the last of `closed`: a piece that doesn't
/// carry those in force at its start, its carry torn by a crash or its keys doubted at its cut, goes on from those
/// before it ([Kept::after]). An item whose newest record in the piece doesn't read stays unknown.
/// Keys the piece says it carries are checked against those before it ([distrust_stale]).
fn kept_over<K, B: ByteSource>(
    closed: &[Done<K>],
    last: &mut LastPiece,
    reader: &TapeReader<B>,
    i: usize,
) -> Result<(), WriteError<B::Error>> {
    if let Some((_, before)) = closed.last() {
        distrust_stale(
            reader,
            i,
            u64::MAX,
            usize::MAX,
            &mut last.kept,
            &before.kept,
        )
        .map_err(WriteError::Read)?;
        let mut older = before.kept.clone();
        for track in &last.unread {
            older.forget(*track);
        }
        // the newest puts are the piece's own, of its close
        let puts = last.kept.take_puts();
        last.kept.after(older, usize::MAX);
        last.kept.set_puts(puts);
    }
    Ok(())
}

/// A closed piece of a chain, and what the piece after it starts from.
type Done<K> = (ChainPiece<K>, LastPiece);

/// The closed pieces of a tape of pieces, the numbers of every piece in it, and the definitions of the last closed one
/// ([closed_in]).
type ClosedIn<K> = (Vec<Done<K>>, ChainNumbers, Option<Definitions>);

/// Each track's last chunk in a piece, by its entry.
type LastChunks = BTreeMap<TrackIdent, IndexEntry>;
/// A piece's last series chunk of level 0 of each track and tile number, by its entry.
type LastSeries = BTreeMap<(crate::TrackId, Option<u128>), IndexEntry>;
/// The newest put of each state track's list ([crate::PutKey]).
type Puts = BTreeMap<crate::index::ListKey, crate::PutKey>;

/// What the piece after a closed one starts from.
struct LastPiece {
    /// It goes on in a next piece, which its close record names
    continued: bool,
    head: PieceHead,
    next_tracks: Vec<TrackStart>,
    /// The ended numbers its head keeps without a row
    ended: EndedNumbers,
    /// Rows of its close didn't read
    rows_lost: bool,
    session: SessionTag,
    next_seq: u64,
    /// The tops of its chunks' ranges, for the monotone relations' newest values
    ranges: Newest,
    /// Each track's last chunk in the piece, by its entry, read only when no later piece holds a chunk of the track
    last_chunks: BTreeMap<TrackIdent, IndexEntry>,
    /// Each series track's last chunk of level 0 in the piece, per tile number, by its entry: its head read only when
    /// no later piece holds a chunk of the track and tile
    last_series: LastSeries,
    /// The newest item of each state track of its next head that reads in it, for the next cut to carry
    kept: Kept,
    /// The plain state tracks whose newest record in it doesn't read
    unread: Vec<TrackNum>,
    /// The holes of the chain its close in force names, of pieces removed on purpose
    removed: Vec<RemovedHole>,
    /// Its close in force says keyed tracks without a row in the next head may have keys before it
    /// ([crate::piece::Close::unlisted_keys_unknown])
    unlisted: bool,
}

/// A piece the chain goes on from, read by [cut_piece].
struct CutPiece {
    piece: Closed,
    last: LastPiece,
    /// Bytes follow its tail, torn by a crash during the cut: a resume of the piece cuts them
    /// ([ResumeError::Continued]), or refuses a good block among them.
    torn: bool,
}

/// The piece in `src` when the chain goes on from it: closed by a cut (its last close record names the next piece);
/// None for any other. Its keys and items go over those of `before`, the pieces right before it. The numbers of a piece
/// it returns go into `numbers`.
fn cut_piece<B: ByteSource, K>(
    src: &B,
    before: &[Done<K>],
    numbers: &mut ChainNumbers,
) -> Result<Option<CutPiece>, WriteError<B::Error>> {
    let reader = TapeReader::open(src).map_err(WriteError::Read)?;
    let end = match reader.pieces().first() {
        Some(p)
            if p.start == 0
                && p.is_closed()
                && p.close.as_ref().is_some_and(|(c, _)| c.next.is_some()) =>
        {
            p.end
        }
        _ => return Ok(None),
    };
    let size = src
        .size()
        .map_err(crate::sink::sink_err("reading a piece's length"))?;
    let torn = reader.pieces().len() > 1 || size > end;
    let (piece, mut last) = read_closed_at(&reader, 0)?;
    kept_over(before, &mut last, &reader, 0)?;
    numbers.take(&reader, 0)?;
    Ok(Some(CutPiece { piece, last, torn }))
}

/// Closed piece `i` of `reader`, from its tail, close and head.
fn read_closed_at<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
) -> Result<(Closed, LastPiece), WriteError<B::Error>> {
    let bad = |what| WriteError::Index(IndexError::Invalid(what));
    let src = reader.source();
    let p = reader.pieces().get(i).ok_or(bad("no such piece"))?;
    let head = reader.head(i).map_err(WriteError::Read)?;
    if let Some(e @ IndexError::UnknownIntegrity { .. }) = head.error {
        return Err(WriteError::Index(e));
    }
    let (Some(tail), Some((close, ranges)), Some((head, starts))) =
        (p.tail, p.close.as_ref(), head.head.as_ref())
    else {
        return Err(bad(
            "a closed piece of a chain has a head, a close and a tail",
        ));
    };
    // the tail carries the session and seq of the last counted block of the piece
    let tail_at = p
        .end
        .checked_sub(crate::reader::wide(TAIL_LEN))
        .ok_or(bad("a piece shorter than its tail"))?;
    let mut header = [0u8; HEADER_LEN];
    src.read_at(tail_at, &mut header)
        .map_err(crate::sink::sink_err("reading a tail"))?;
    let id = block_id(&header).ok_or(bad("a tail shorter than a header"))?;
    // the tail's seq is the last counted block's, or 0 (a first piece) or the piece before's when it holds none
    let next_seq = if head.prev.is_none() && !holds_counted(reader, i)? {
        0
    } else {
        id.seq.wrapping_add(1)
    };
    let ended = reader.head(i).map_err(WriteError::Read)?.ended.clone();
    let next_tracks = crate::index::next_starts(starts, ranges);
    let (mut newest, last_chunks, last_series, puts) = last_chunks_of(reader, i, ranges)?;
    newest.count_rows(reader, i, (close, ranges))?;
    let (mut kept, unread) = kept_of(reader, i, &next_tracks)?;
    kept.set_puts(puts);
    Ok((
        Closed {
            hash: close.hash,
            len: tail.piece_len,
            ident: close.ident,
            next: close.next,
            start: p.start,
            tracks: next_tracks.clone(),
            states_unknown: 0,
            keys_unknown: 0,
        },
        LastPiece {
            continued: close.next.is_some(),
            head: *head,
            next_tracks,
            ended,
            rows_lost: p.rows_lost,
            session: id.session,
            next_seq,
            ranges: newest,
            last_chunks,
            last_series,
            kept,
            unread,
            removed: p.removed.clone(),
            unlisted: close.unlisted_keys_unknown || head.unlisted_keys_unknown,
        },
    ))
}

/// The numbers a chain's resume reads from its pieces, oldest first, and the definitions it could not read.
#[derive(Default)]
struct ChainNumbers {
    numbers: crate::Numbers,
    unread: usize,
}

impl ChainNumbers {
    /// Take the numbers of piece `i` of `reader` up to its last close, over those taken: its head's rows, the track
    /// and clock definitions in force at that close, then the close's rows. A piece without a close gives none: its
    /// resume reads it whole. A definition that doesn't read, or that doesn't decode, is counted unread, and so is a
    /// stretch the index doesn't cover; a lookup whose budget ran out counts once.
    fn take<B: ByteSource>(
        &mut self,
        reader: &TapeReader<B>,
        i: usize,
    ) -> Result<(), WriteError<B::Error>> {
        let Some(p) = reader.pieces().get(i) else {
            return Ok(());
        };
        let Some(close_at) = p.close_offset else {
            return Ok(());
        };
        let head = reader.head(i).map_err(WriteError::Read)?;
        self.numbers.end_all(&head.ended);
        for r in head.head.iter().flat_map(|(_, rows)| rows) {
            self.numbers
                .take_track(r.track_number, r.track_id, r.owner.0);
        }
        let defs = reader
            .definitions_of(i, close_at, |s| {
                matches!(
                    s,
                    crate::state::Slot::Track { .. } | crate::state::Slot::Clock { .. }
                )
            })
            .map_err(WriteError::Read)?;
        self.unread = self
            .unread
            .saturating_add(defs.lost.len())
            .saturating_add(defs.uncovered.len())
            .saturating_add(usize::from(defs.spent));
        for s in defs.items.values() {
            match <crate::Describe<'_> as shrink_wrap::DeserializeShrinkWrap>::from_ww_bytes(
                &s.item,
            ) {
                Ok(crate::Describe::Track(t)) => self.numbers.take_track(t.number, t.id(), t.owner),
                Ok(crate::Describe::Clock(c)) => self.numbers.take_clock(c.number, c.key, c.owner),
                _ => self.unread = self.unread.saturating_add(1),
            }
        }
        for r in p.close.iter().flat_map(|(_, rows)| rows) {
            self.numbers
                .take_track(r.track_number, r.track_id, r.owner.0);
        }
        Ok(())
    }

    /// `resumed` with the numbers of the resumed piece over these: what an application numbers the tracks and clocks
    /// it defines again by ([Resumed::numbers]), and the definitions not read ([Resumed::numbers_unread]).
    fn under(mut self, mut resumed: Resumed) -> Resumed {
        self.numbers.take_all(&resumed.numbers);
        resumed.numbers = self.numbers;
        resumed.numbers_unread = resumed.numbers_unread.saturating_add(self.unread);
        resumed
    }
}

/// The newest item of each state track of rows `rows` in piece `i` of `reader` that reads, oldest first: what the
/// writer of the piece kept for its cut ([crate::writer]), and every live key of each keyed state track. A state
/// that only older pieces hold isn't read; the keys are complete when the piece carried those in force at its start.
/// Beside it the plain state tracks whose newest record in the piece doesn't read.
fn kept_of<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    rows: &[TrackStart],
) -> Result<(Kept, Vec<TrackNum>), WriteError<B::Error>> {
    let keys: BTreeMap<TrackNum, TrackIdent> = rows
        .iter()
        .map(|t| (t.track_number, (t.track_id, t.owner)))
        .collect();
    let mut kept = Kept::default();
    let unread =
        crate::writer::resume::read_states(reader, i, &keys, u64::MAX, usize::MAX, &mut kept)
            .map_err(WriteError::Read)?;
    // every live key of each keyed track as of the close: the piece's own and those its head carried
    let p = reader.pieces().get(i);
    let head = match p {
        Some(_) => reader.head(i).map_err(WriteError::Read)?.head.as_ref(),
        None => None,
    };
    let head_rows = head.map_or(&[][..], |(_, r)| r);
    let before = p.and_then(|p| p.close_offset).unwrap_or(u64::MAX);
    // uncapped like the plain items: the writer's keep_after counts both under its kept_bytes_max
    crate::writer::resume::read_keys(reader, i, head_rows, &keys, before, usize::MAX, &mut kept)
        .map_err(WriteError::Read)?;
    Ok((kept, unread))
}

/// The tops of the chunks' ranges of the tracks of piece `i` of `reader`, whose close lists `rows`, from each
/// track's last break on ([FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK)), each track's last chunk in the
/// piece, by its entry, unread, each series track's last chunk of level 0 per tile, and the newest put of each
/// state track's list. Where a damaged index leaves blocks out, the newest of each may be among them: every track with
/// chunks is unread, and the rest is empty.
fn last_chunks_of<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
    rows: &[crate::piece::TrackRange],
) -> Result<(Newest, LastChunks, LastSeries, Puts), WriteError<B::Error>> {
    let entries = reader.entries(i).map_err(WriteError::Read)?;
    if reader
        .misses_blocks(i, u64::MAX)
        .map_err(WriteError::Read)?
    {
        let newest = unread_newest(rows);
        return Ok((newest, LastChunks::new(), LastSeries::new(), Puts::new()));
    }
    let puts = crate::index::newest_puts(entries.iter());
    let (newest, last) = last_chunks_in(&entries, rows);
    let mut series = LastSeries::new();
    for &e in entries
        .iter()
        .filter(|e| e.kind == crate::BlockKind::Series && e.level == 0)
    {
        let key = (e.track_id, e.tile);
        if series.get(&key).is_none_or(|l| l.offset < e.offset) {
            series.insert(key, e);
        }
    }
    Ok((newest, last, series, puts))
}

/// [last_chunks_of] the index entries `entries` of a piece.
fn last_chunks_in(
    entries: &[IndexEntry],
    rows: &[crate::piece::TrackRange],
) -> (Newest, LastChunks) {
    let mut ranges = Newest::default();
    let mut last: BTreeMap<TrackIdent, IndexEntry> = BTreeMap::new();
    let mut owners: BTreeMap<(crate::TrackId, TrackNum), OwnerId> = BTreeMap::new();
    for r in rows {
        owners
            .entry((r.track_id, r.track_number))
            .or_insert(r.owner);
    }
    for &e in entries {
        if e.kind != crate::BlockKind::Events || e.repeat {
            continue;
        }
        // the owner by the close's row of the track; a track it doesn't list is of the piece's owner
        let owner = e
            .track()
            .and_then(|n| owners.get(&(e.track_id, n)))
            .map_or(OwnerId::NONE, |o| *o);
        let key = (e.track_id, owner);
        // a track's entries come by offset: a break forgets the ranges before it
        if e.relation_break {
            ranges.restart(key);
        }
        if let Some((_, hi)) = e.range {
            ranges.seed_range(key, hi);
        }
        if last.get(&key).is_none_or(|l| l.offset < e.offset) {
            last.insert(key, e);
        }
    }
    (ranges, last)
}

/// The newest values of a piece whose close lists `rows` and whose blocks are not all known: each track the rows give
/// chunks is unread.
fn unread_newest(rows: &[crate::piece::TrackRange]) -> Newest {
    let mut newest = Newest::default();
    for r in rows.iter().filter(|r| r.chunks > 0) {
        newest.seed_unread((r.track_id, r.owner));
    }
    newest
}

/// The newest values of the monotone relations of a piece at `start` in `src` up to its close in force, which lists
/// `rows`, from its index entries `entries`: the tops of its chunks' ranges and the relation columns of each track's
/// last chunk, one chunk per track. Without entries (the index chain doesn't read, damage in an older final index),
/// each track the rows give chunks is unread: its next chunk is refused unless the caller accepts a break.
pub(crate) fn newest_of_piece<B: ByteSource>(
    src: &B,
    start: u64,
    entries: Option<&[IndexEntry]>,
    rows: &[crate::piece::TrackRange],
) -> Result<Newest, WriteError<B::Error>> {
    let Some(entries) = entries else {
        return Ok(unread_newest(rows));
    };
    let (mut newest, last) = last_chunks_in(entries, rows);
    let mut buf = Vec::new();
    for (key, e) in &last {
        let chunk = if read_listed(src, start, e, &mut buf)? {
            crate::Block::read(&buf).ok().and_then(|b| b.chunk())
        } else {
            None
        };
        match chunk {
            Some(c) => newest.seed_chunk(*key, &c),
            None => newest.seed_unread(*key),
        }
    }
    Ok(newest)
}

/// The grids of a piece at `start` in `src` up to its close in force, from its index entries `entries`: each series
/// track and tile's newest chunk of level 0 in sample order, as a writer placing the counted chunks by offset found
/// it, its head read; one head per track and tile. Without entries, or where that head doesn't read, the track and
/// tile have none: its next chunk is marked.
pub(crate) fn grids_of_piece<B: ByteSource>(
    src: &B,
    start: u64,
    entries: Option<&[IndexEntry]>,
) -> Result<Grids, WriteError<B::Error>> {
    let mut grids = Grids::default();
    let Some(entries) = entries else {
        return Ok(grids);
    };
    let mut series: Vec<&IndexEntry> = entries
        .iter()
        .filter(|e| e.kind == crate::BlockKind::Series && e.level == 0 && !e.repeat)
        .collect();
    series.sort_by_key(|e| e.offset);
    // as [Newest::then](crate::series::marks::Newest::then) takes them
    let mut newest: BTreeMap<(crate::TrackId, Option<u128>), &IndexEntry> = BTreeMap::new();
    for e in series {
        let key = (e.track_id, e.tile);
        if newest
            .get(&key)
            .is_none_or(|n| e.first_item >= n.end_item())
        {
            newest.insert(key, e);
        }
    }
    for e in newest.values() {
        if let Some(head) = listed_head(src, start, e)? {
            grids.kept(&head);
        }
    }
    Ok(grids)
}

/// Reads the chunk block that entry `e` of the piece at `start` in `src` lists into `buf`; false when its length
/// or offset can't be a block's.
fn read_listed<B: ByteSource>(
    src: &B,
    start: u64,
    e: &IndexEntry,
    buf: &mut Vec<u8>,
) -> Result<bool, WriteError<B::Error>> {
    // an entry read from the file: a block's length at most
    let Ok(len) = crate::FromFile::new(e.len).at_most(crate::MAX_BLOCK_LEN) else {
        return Ok(false);
    };
    let Some(at) = start.checked_add(e.offset) else {
        return Ok(false);
    };
    buf.resize(len, 0);
    src.read_at(at, buf).map_err(crate::sink::sink_err(
        "reading a piece's last chunk of a track",
    ))?;
    Ok(true)
}

/// The newest values of the monotone relations of the pieces `closed`, in order: the tops of every piece's
/// ranges, and the relation columns of each track's last chunk in the newest piece that holds a chunk of the track,
/// read by `read` (which fills the buffer with the block an entry of a closed piece lists, false when it can't).
/// A track whose newest last chunk doesn't read is unread. One chunk per track is read, at most
/// [MAX_BLOCK_LEN](crate::MAX_BLOCK_LEN) bytes.
fn newest_in<K, E>(
    closed: &[Done<K>],
    mut read: impl FnMut(&ChainPiece<K>, &IndexEntry, &mut Vec<u8>) -> Result<bool, WriteError<E>>,
) -> Result<Newest, WriteError<E>> {
    let mut newest = Newest::default();
    for (_, last) in closed {
        let mut later = last.ranges.clone();
        later.after(&newest);
        newest = later;
    }
    let mut known: BTreeSet<TrackIdent> = BTreeSet::new();
    let mut buf = Vec::new();
    for (done, last) in closed.iter().rev() {
        for (key, e) in &last.last_chunks {
            if !known.insert(*key) {
                continue;
            }
            let chunk = if read(done, e, &mut buf)? {
                crate::Block::read(&buf).ok().and_then(|b| b.chunk())
            } else {
                None
            };
            match chunk {
                Some(c) => newest.seed_chunk(*key, &c),
                None => newest.seed_unread(*key),
            }
        }
    }
    Ok(newest)
}

/// The grids of the series tracks' newest chunks in the pieces `closed`: each track and tile's last chunk of level 0
/// in the newest piece that holds one, its head read by `read` (None where it doesn't read: that track and tile get
/// no grid, and its next chunk starts one). One head per track and tile is read.
fn grids_in<K, E>(
    closed: &[Done<K>],
    mut read: impl FnMut(&ChainPiece<K>, &IndexEntry) -> Result<Option<ChunkHead>, WriteError<E>>,
) -> Result<Grids, WriteError<E>> {
    let mut grids = Grids::default();
    let mut known = BTreeSet::new();
    for (done, last) in closed.iter().rev() {
        for (key, e) in &last.last_series {
            if !known.insert(*key) {
                continue;
            }
            if let Some(head) = read(done, e)? {
                grids.seed(&head);
            }
        }
    }
    Ok(grids)
}

/// The head of the chunk that entry `e` of the piece at `start` in `src` lists; None when it doesn't read as the
/// chunk the entry names. The head is read alone: its length is within the entry's and [MAX_BLOCK_LEN](crate::MAX_BLOCK_LEN).
fn listed_head<B: ByteSource>(
    src: &B,
    start: u64,
    e: &IndexEntry,
) -> Result<Option<ChunkHead>, WriteError<B::Error>> {
    let Ok(len) = crate::FromFile::new(e.len).at_most(crate::MAX_BLOCK_LEN) else {
        return Ok(None);
    };
    let Some(at) = start.checked_add(e.offset) else {
        return Ok(None);
    };
    let err = crate::sink::sink_err("reading a piece's last chunk head of a track");
    let mut buf = alloc::vec![0u8; crate::chunk::CHUNK_HEAD_PREFIX];
    if len < buf.len() {
        return Ok(None);
    }
    src.read_at(at, &mut buf).map_err(err)?;
    let Some(head_len) = ChunkHead::head_len(&buf).ok().filter(|n| *n <= len) else {
        return Ok(None);
    };
    buf.resize(head_len, 0);
    let err = crate::sink::sink_err("reading a piece's last chunk head of a track");
    src.read_at(at, &mut buf).map_err(err)?;
    Ok(ChunkHead::read_head(&buf).ok().filter(|h| e.names_chunk(h)))
}

/// Whether piece `i` of `reader` holds a block its writer counted: one the index lists that isn't marked
/// FLAG_REPEAT. Blocks a damaged index leaves out count: a seq is passed over rather than given twice.
fn holds_counted<B: ByteSource>(
    reader: &TapeReader<B>,
    i: usize,
) -> Result<bool, WriteError<B::Error>> {
    let entries = reader.entries(i).map_err(WriteError::Read)?;
    Ok(entries.iter().any(|e| !e.repeat)
        || reader
            .misses_blocks(i, u64::MAX)
            .map_err(WriteError::Read)?)
}
