//! What the writing thread, the control and the handles share: the queue, the failure, the counters; and what goes
//! through the queue.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use ww_tape::chunk::ChunkHead;
use ww_tape::{
    ChainPiece, CloseReason, ColumnSpec, CutPolicy, Definitions, DescribeError, ItemHash,
    NearPolicy, PieceStore, PiecesLeft, TrackFacts, TrackNum, WriteError,
};

use crate::MuxStats;
use crate::clock::Instant;
use crate::error::{GroupUnitPut, MuxError, Unit};
use crate::items::ItemCarry;
use crate::open::Complete;
use crate::placing::PlacedTx;
use crate::progress::Watch;
use crate::queue::{Queue, lock};
use crate::reply::ReplyTx;
use crate::summaries::ChunkSummary;
use ww_tape::ClockNum;

/// Buffers a handle keeps for reuse, at most: those past it are freed.
pub const RETURNED_BUFFERS_MAX: usize = 64;

/// How a block of a [RelayHandle](crate::RelayHandle) is placed.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum RelayMode {
    /// As [PieceChain::relay_block](ww_tape::PieceChain::relay_block): a block of puts has its definitions held by
    /// the mux; other blocks are written in their producer's session.
    #[default]
    Relay,
    /// As [PieceChain::adopt_block](ww_tape::PieceChain::adopt_block): renumbered into the writer's session, a
    /// jump in the producer's seq kept as a jump.
    Adopt,
}

/// How the mux places a block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum BlockHow {
    /// A records block renumbered as the writer's next block, then written.
    Records,
    Relay(RelayMode),
}

/// The reply to a control call.
pub(crate) type Done<E> = ReplyTx<Result<(), MuxError<E>>>;

/// The reply to a close: every piece of the chain.
pub(crate) type ClosedTx<T> =
    ReplyTx<Result<Vec<ChainPiece<<T as PieceStore>::Key>>, MuxError<<T as PieceStore>::Error>>>;

/// What a removal left in the store of a mux over store `T`: the pieces whose delete failed ([ww_tape::PiecesLeft]).
pub(crate) type LeftIn<T> = PiecesLeft<<T as PieceStore>::Key, <T as PieceStore>::Error>;

/// The reply to a removal: the pieces left in the store, if any.
pub(crate) type LeftTx<T> = ReplyTx<Result<Option<LeftIn<T>>, MuxError<<T as PieceStore>::Error>>>;

/// What goes through the queue.
pub(crate) enum Work<T: PieceStore> {
    Chunk {
        from: Arc<Slot<T::Error>>,
        head: Box<ChunkHead>,
        columns: Vec<(ColumnSpec, Vec<u8>)>,
        /// The payload's hash, computed by the handle ([ww_tape::piece::columns_payload_hash]); None below
        /// [Integrity::Full](ww_tape::Integrity::Full)
        hash: Option<[u8; 32]>,
        /// The leaves of the track's summaries the handle computed
        summary: Option<Box<ChunkSummary>>,
        /// A grid tile chunk's overview chunks, placed right after it in the same piece
        overviews: Vec<Follower>,
        /// Where to say the chunk was placed ([crate::ChunkSender::send_placed])
        placed: Option<PlacedTx>,
    },
    Block {
        from: Arc<Slot<T::Error>>,
        how: BlockHow,
        block: Vec<u8>,
    },
    Put {
        from: Arc<Slot<T::Error>>,
        track: TrackNum,
        ticks: i64,
        item: Vec<u8>,
        /// The item is a [KeyedItem](ww_tape::KeyedItem): put by key
        keyed: bool,
    },
    /// A group of puts, taken whole or not at all ([ww_tape::TapeWriter::put_group]).
    PutGroup {
        from: Arc<Slot<T::Error>>,
        puts: Vec<GroupUnitPut>,
    },
    /// A typed item, encoded as its definition ([ww_tape::Describe::Item]), to put and hold as `carry` says.
    PutItem {
        item: Vec<u8>,
        carry: ItemCarry,
        reply: ReplyTx<Result<ItemHash, MuxError<T::Error>>>,
    },
    /// Put the definitions of tracks without data, and hold the tracks for later pieces.
    PutDefinitions {
        tracks: Vec<TrackNum>,
        reply: Done<T::Error>,
    },
    /// Hold a typed item no more.
    ReleaseItem {
        hash: ItemHash,
        reply: ReplyTx<bool>,
    },
    /// A track, encoded ([crate::define::track]).
    DefineTrack {
        item: Vec<u8>,
        reply: ReplyTx<Result<TrackNum, DescribeError>>,
    },
    /// A clock and maps from it, encoded ([crate::define::clock]).
    DefineClock {
        items: Vec<Vec<u8>>,
        reply: ReplyTx<Result<ClockNum, DescribeError>>,
    },
    /// Maps, bundles and schemas, encoded, held as one batch.
    DefineAll {
        items: Vec<Vec<u8>>,
        reply: ReplyTx<Result<(), DescribeError>>,
    },
    Facts {
        track: TrackNum,
        reply: ReplyTx<Option<TrackFacts>>,
    },
    /// A handle of a track without summaries is made: a tree a resume rebuilt of the track is dropped.
    Plain {
        track: TrackNum,
        reply: ReplyTx<()>,
    },
    /// The most bytes of a track's summary blocks, for its trees started later.
    SummaryBlocks {
        track: TrackNum,
        bytes: crate::SummaryBlockBytes,
        reply: ReplyTx<()>,
    },
    /// A track's definition, encoded.
    TrackDef {
        track: TrackNum,
        reply: ReplyTx<Option<Vec<u8>>>,
    },
    Definitions {
        reply: ReplyTx<Definitions>,
    },
    /// The item number the next chunk of a track starts at ([ww_tape::PieceChain::next_item]).
    NextItem {
        track: TrackNum,
        reply: ReplyTx<Option<ww_tape::ItemNum>>,
    },
    /// Whether that number is known ([ww_tape::TapeWriter::next_item_proven]).
    NextItemProven {
        track: TrackNum,
        reply: ReplyTx<Result<bool, MuxError<T::Error>>>,
    },
    /// The caller states where a track goes on ([ww_tape::TapeWriter::accept_next_item]).
    AcceptNextItem {
        track: TrackNum,
        next: ww_tape::ItemNum,
        reply: Done<T::Error>,
    },
    /// A call on the chain itself.
    Control(Control<T>),
    Close {
        reason: CloseReason,
        reply: ClosedTx<T>,
    },
    /// The mux dropped: place what came before, leave the piece unclosed.
    Stop,
}

/// What a [Control::Removal] does with the chain; it sends its own answer on.
pub(crate) type RemovalCall<T> = Box<
    dyn FnOnce(&mut ww_tape::PieceChain<T>) -> Result<(), WriteError<<T as PieceStore>::Error>>
        + Send,
>;

/// A call on the chain itself, in line with the units: a cut, another policy, a removal, a call on its store, a flush.
pub(crate) enum Control<T: PieceStore> {
    Cut {
        reply: Done<T::Error>,
    },
    /// Another policy for the cuts from now on ([ww_tape::PieceChain::set_cut_policy]).
    CutPolicy {
        cut: CutPolicy,
        reply: Done<T::Error>,
    },
    /// Another policy for the copies from now on ([ww_tape::TapeWriter::set_near_policy]).
    NearPolicy {
        near: NearPolicy,
        reply: Done<T::Error>,
    },
    /// Closed pieces removed on purpose ([ww_tape::PieceChain::remove]).
    Remove {
        seqs: Vec<u64>,
        reply: LeftTx<T>,
    },
    /// Tracks ended for good ([ww_tape::PieceChain::end_tracks]).
    EndTracks {
        tracks: Vec<(ww_tape::TrackId, ww_tape::OwnerId)>,
        reply: ReplyTx<Result<usize, MuxError<T::Error>>>,
    },
    /// A call on the chain about pieces removed or to remove, such as naming them ([ww_tape::PieceChain::name_removed]).
    Removal {
        call: RemovalCall<T>,
        reply: Done<T::Error>,
    },
    /// A call on the chain's store, between the units sent before and after it ([crate::TapeMux::with_store]).
    Store {
        call: Box<dyn FnOnce(&mut T) + Send>,
        reply: Done<T::Error>,
    },
    /// Everything before it placed; with `sync`, durable.
    Flush {
        sync: bool,
        reply: Done<T::Error>,
    },
}

/// A chunk placed right after the chunk of its unit, in the same piece: a grid tile chunk's overview.
pub(crate) struct Follower {
    pub head: ChunkHead,
    pub columns: Vec<(ColumnSpec, Vec<u8>)>,
    /// As [Work::Chunk]'s hash
    pub hash: Option<[u8; 32]>,
}

impl<T: PieceStore> Work<T> {
    /// The unit a handle sent, for [MuxError::Full]; a control's work gives none.
    pub(crate) fn into_unit(self) -> Option<Unit> {
        match self {
            Self::Chunk { head, columns, .. } => Some(Unit::Chunk { head, columns }),
            Self::Block { block, .. } => Some(Unit::Block(block)),
            Self::Put {
                ticks, item, keyed, ..
            } => Some(Unit::Put { ticks, item, keyed }),
            Self::PutGroup { puts, .. } => Some(Unit::Group(puts)),
            _ => None,
        }
    }
}

/// A handle's own share: the writer's refusal of one of its units, and buffers given back for reuse.
pub(crate) struct Slot<E> {
    refused: Mutex<Option<WriteError<E>>>,
    buffers: Mutex<Vec<Vec<u8>>>,
}

impl<E> Slot<E> {
    pub(crate) fn new() -> Self {
        Self {
            refused: Mutex::new(None),
            buffers: Mutex::new(Vec::new()),
        }
    }

    /// Keep the writer's refusal of a unit for the handle's next call; the first one, when several wait.
    pub(crate) fn refuse(&self, e: WriteError<E>) {
        lock(&self.refused).get_or_insert(e);
    }

    pub(crate) fn take_refused(&self) -> Option<WriteError<E>> {
        lock(&self.refused).take()
    }

    /// Keep `buf` for the handle to reuse, emptied.
    pub(crate) fn give_back(&self, mut buf: Vec<u8>) {
        let mut b = lock(&self.buffers);
        if b.len() < RETURNED_BUFFERS_MAX && buf.capacity() > 0 {
            buf.clear();
            b.push(buf);
        }
    }

    /// A buffer given back, or a new one.
    pub(crate) fn buffer(&self) -> Vec<u8> {
        lock(&self.buffers).pop().unwrap_or_default()
    }
}

/// Counters for [MuxStats].
#[derive(Default)]
pub(crate) struct Counters {
    pub drops: AtomicU64,
    pub drops_by_track: Mutex<BTreeMap<TrackNum, u64>>,
    pub placed_units: AtomicU64,
    pub placed_bytes: AtomicU64,
    pub refused: AtomicU64,
    pub lost: AtomicU64,
    pub latency_complete_count: AtomicU64,
}

impl Counters {
    pub(crate) fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn drop_on(&self, track: Option<TrackNum>) {
        Self::add(&self.drops, 1);
        if let Some(t) = track {
            let mut m = lock(&self.drops_by_track);
            let n = m.entry(t).or_insert(0);
            *n = n.saturating_add(1);
        }
    }
}

/// What the writing thread, the control and the handles share.
pub(crate) struct Shared<T: PieceStore> {
    pub queue: Queue<Work<T>>,
    /// The failure that stopped the chain, set once.
    pub failure: OnceLock<Arc<WriteError<T::Error>>>,
    pub counters: Counters,
    pub queue_bytes: u64,
    pub watch: Arc<Watch>,
    /// The open chunks of the typed handles, which the writing thread completes when their latency is up
    pub open_chunks: Mutex<Vec<Weak<dyn Complete<T>>>>,
    /// What the open chunks' deadlines count from
    pub epoch: Instant,
    /// The chain's pieces are of [Integrity::Full](ww_tape::Integrity::Full): a handle hashes each chunk's payload on
    /// its own thread
    pub hash_payloads: bool,
    /// The bytes tracks a [BytesHandle](crate::BytesHandle) writes, one handle each
    pub bytes_held: Mutex<std::collections::BTreeSet<TrackNum>>,
}

impl<T: PieceStore> Shared<T> {
    pub(crate) fn new(queue_bytes: u64, hash_payloads: bool) -> Self {
        Self {
            hash_payloads,
            queue: Queue::new(queue_bytes),
            failure: OnceLock::new(),
            counters: Counters::default(),
            queue_bytes,
            watch: Arc::new(Watch::new()),
            open_chunks: Mutex::new(Vec::new()),
            epoch: Instant::now(),
            bytes_held: Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    /// Why the queue took nothing: the failure when there was one, else closed.
    pub(crate) fn ended(&self) -> MuxError<T::Error> {
        match self.failure.get() {
            Some(f) => MuxError::Failed(f.clone()),
            None => MuxError::Closed,
        }
    }

    /// Stop the chain for good on `e`: every handle's next call returns it.
    pub(crate) fn fail(&self, e: WriteError<T::Error>) -> Arc<WriteError<T::Error>> {
        let failure = self.failure.get_or_init(|| Arc::new(e)).clone();
        self.queue.close();
        failure
    }

    pub(crate) fn stats(&self) -> MuxStats {
        let c = &self.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let (queued_bytes, waits, waiting) = self.queue.levels();
        MuxStats {
            queued_bytes,
            queue_bytes: self.queue_bytes,
            waits,
            waiting,
            drops: get(&c.drops),
            drops_by_track: lock(&c.drops_by_track)
                .iter()
                .map(|(t, n)| (*t, *n))
                .collect(),
            placed_units: get(&c.placed_units),
            placed_bytes: get(&c.placed_bytes),
            refused: get(&c.refused),
            lost: get(&c.lost),
            latency_complete_count: get(&c.latency_complete_count),
            failed: self.failure.get().is_some(),
        }
    }

    /// Send control work `w` and wait for its reply from `rx`, as a future. Dropped once sent, the work is done all
    /// the same.
    pub(crate) async fn control_async<R>(
        &self,
        w: Work<T>,
        rx: crate::reply::ReplyRx<R>,
    ) -> Result<R, MuxError<T::Error>> {
        if self.queue.push_control(w, false).is_err() {
            return Err(self.ended());
        }
        rx.await.ok_or_else(|| self.ended())
    }
}
