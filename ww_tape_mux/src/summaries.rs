//! The summaries of the typed handles' tracks on the writing thread: the leaves a handle computed go into a tree per
//! track and piece, whose blocks are deferred into the piece.
//!
//! # After a crash
//!
//! A resumed mux rebuilds the trees of the piece the crash tore before it writes anything ([Trees::rebuild]): each
//! chunk the piece kept is read back and its leaves computed again, as its handle computed them, into the trees as
//! they grew. The summary blocks the piece kept are not deferred again, those the crash lost are, in the order they
//! were made; so the piece goes on as it would have without the crash. A tree goes on with as many nodes per block as the
//! kept blocks have, whatever size this writer asks for: a block of another size would cover their items again. It is ended
//! where the piece kept blocks of its end.

use std::collections::{BTreeMap, BTreeSet};

use exact_units::Bytes;
use shrink_wrap::DeserializeShrinkWrap;
use ww_tape::chunk::ChunkHead;
use ww_tape::index::IndexEntry;
use ww_tape::{
    Block, BlockKind, Definitions, Describe, FromFile, ItemNum, MAX_BLOCK_LEN, PieceChain,
    PieceStore, Ratio64, SampleShape, Slot, TapeSink, TileCoords, TrackNum, WriteError,
};
use ww_tape_summary::{
    BuildError, EventFields, EventTree, ItemRun, LEVEL_MAX, SeriesLeaf, SeriesStart,
    SeriesSummarySpec, SeriesTree,
};

use crate::kept::{Kept, Key};

/// The leaves of one chunk's items, as its handle computed them.
#[expect(
    clippy::large_enum_variant,
    reason = "one per chunk, moved once to the writing thread; a boxed tile would cost an allocation per chunk"
)]
pub(crate) enum ChunkSummary {
    Events {
        fields: EventFields,
        /// Runs within one level-0 node each, with their first items
        runs: Vec<(ItemNum, ItemRun)>,
    },
    Series {
        shape: SampleShape,
        period: Ratio64,
        spec: SeriesSummarySpec,
        leaves: Vec<SeriesLeaf>,
        /// The grid tile the chunk holds, [TileCoords::NONE] for a series: each tile has a tree of its own
        tile: TileCoords,
        /// Cells of one time step of the tile, 1 for a series
        tile_cells: u64,
    },
}

impl ChunkSummary {
    /// Whether the leaves cover exactly the items of the chunk of `head`: from its first item, one after another, as
    /// many as it holds (time steps for a series).
    pub(crate) fn covers(&self, head: &ChunkHead) -> bool {
        let spans: Vec<(u64, u64)> = match self {
            Self::Events { runs, .. } => runs.iter().map(|(f, r)| (f.get(), r.count)).collect(),
            Self::Series { leaves, .. } => leaves
                .iter()
                .map(|l| (l.first_item.get(), l.samples))
                .collect(),
        };
        let mut next = head.first_item.get();
        for (first, n) in spans {
            if first != next {
                return false;
            }
            let Some(after) = next.checked_add(n) else {
                return false;
            };
            next = after;
        }
        head.first_item.get().checked_add(u64::from(head.count)) == Some(next)
    }
}

enum Tree {
    Events(EventTree),
    Series(Box<SeriesTree>),
}

impl Tree {
    fn next_item(&self) -> ItemNum {
        match self {
            Self::Events(t) => t.next_item(),
            Self::Series(t) => t.next_item(),
        }
    }

    fn finish(&mut self) -> Result<Vec<Vec<u8>>, BuildError> {
        match self {
            Self::Events(t) => {
                t.finish()?;
                Ok(t.take_blocks())
            }
            Self::Series(t) => {
                t.finish()?;
                Ok(t.take_blocks())
            }
        }
    }

    fn take_blocks(&mut self) -> Vec<Vec<u8>> {
        match self {
            Self::Events(t) => t.take_blocks(),
            Self::Series(t) => t.take_blocks(),
        }
    }
}

/// What became of a chunk's summary.
pub(crate) enum Added {
    Done,
    /// The leaves didn't fit the track's tree: a handle's bug. The tree is dropped; the next chunk starts another.
    Refused,
}

/// The most bytes of the summary blocks of a track, for [TapeMux::set_summary_block_bytes](crate::TapeMux::set_summary_block_bytes).
///
/// Nearly all blocks of a tree are of its lowest level: each level above has a sixteenth of the nodes of the one below. A
/// level is there for a reader only once its first block is full, which 16 times the nodes below fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryBlockBytes {
    /// Blocks of level 0: large ones make fewer index entries.
    pub lowest: Bytes<u32>,
    /// Blocks of the levels above: small ones are full, and so readable, sooner.
    pub above: Bytes<u32>,
}

impl SummaryBlockBytes {
    /// The same size at every level.
    pub const fn all(bytes: Bytes<u32>) -> Self {
        Self {
            lowest: bytes,
            above: bytes,
        }
    }
}

/// The summary trees of the piece being written, one per track, or per tile of a grid, with leaves in it.
pub(crate) struct Trees {
    /// The piece the trees are of
    seq: u64,
    trees: BTreeMap<Key, Tree>,
    /// Summary blocks of the piece a resume kept: placed before the crash, not deferred again
    kept: Kept,
    /// Trees a resume rebuilt of which the piece kept no block: the mux may not have built them (a track written
    /// without summaries), dropped when their track's next chunk comes without a summary
    unconfirmed: BTreeSet<Key>,
    /// Tracks a handle without summaries was made for: a resume that comes after builds no tree for them
    plain: BTreeSet<TrackNum>,
    /// The most bytes of the summary blocks of the tracks it was set for, the builders' defaults for the others
    block_bytes: BTreeMap<TrackNum, SummaryBlockBytes>,
}

impl Trees {
    pub(crate) fn new(seq: u64) -> Self {
        Self {
            seq,
            trees: BTreeMap::new(),
            kept: Kept::default(),
            unconfirmed: BTreeSet::new(),
            plain: BTreeSet::new(),
            block_bytes: BTreeMap::new(),
        }
    }

    /// Keep the blocks of the trees of `track` started from now on within `bytes`.
    pub(crate) fn set_block_bytes(&mut self, track: TrackNum, bytes: SummaryBlockBytes) {
        self.block_bytes.insert(track, bytes);
    }

    /// Rebuild the trees of the piece a resume kept the blocks `entries` of: each chunk of a track `defs` holds read
    /// back and added as its handle added it. The kept summary blocks are not deferred again; those lost are, in the
    /// order they were made. Before anything else is written after the resume. The chunks whose summaries didn't
    /// fit their tree, refused.
    pub(crate) fn rebuild<T: PieceStore>(
        &mut self,
        chain: &mut PieceChain<T>,
        defs: &Definitions,
        entries: &[IndexEntry],
    ) -> Result<u64, WriteError<T::Error>> {
        self.seq = chain.seq();
        let mut buf = Vec::new();
        // a kept block is known by its head: a tile's coordinates are in it, an entry a scan made has no tile number
        self.kept = Kept::default();
        for e in entries.iter().filter(|e| e.kind.is_summary()) {
            if read_block(chain.writer()?.sink(), e, &mut buf)
                .map_err(ww_tape::sink::sink_err("reading a kept summary block back"))?
                .is_some()
            {
                self.kept.note(&buf);
            }
        }
        let mut refused = 0u64;
        let plain: BTreeSet<u32> = self.plain.iter().map(|t| t.get()).collect();
        for e in entries
            .iter()
            .filter(|e| matches!(e.kind, BlockKind::Events | BlockKind::Series))
            .filter(|e| !plain.contains(&e.number))
        {
            let Some((head, summary)) = read_back(chain.writer()?.sink(), defs, e, &mut buf)
                .map_err(ww_tape::sink::sink_err("reading a kept chunk back"))?
            else {
                continue;
            };
            self.end_as_kept(chain, defs, (head.track_number, head.tile))?;
            if let Added::Refused = self.add(chain, defs, &head, summary)? {
                refused = refused.saturating_add(1);
            }
        }
        let rebuilt: Vec<Key> = self.trees.keys().copied().collect();
        for key in rebuilt {
            self.end_as_kept(chain, defs, key)?;
        }
        let kept_of = self.kept.keys();
        self.unconfirmed = self
            .trees
            .keys()
            .filter(|k| !kept_of.contains(k))
            .copied()
            .collect();
        Ok(refused)
    }

    /// End the tree `key` where the writer before ended it, stopped before its piece was closed: what comes next goes
    /// into a tree of its own, as after a close, and the blocks lost of the end are deferred.
    fn end_as_kept<T: PieceStore>(
        &mut self,
        chain: &mut PieceChain<T>,
        defs: &Definitions,
        key: Key,
    ) -> Result<(), WriteError<T::Error>> {
        if self
            .trees
            .get(&key)
            .is_some_and(|t| self.kept.is_ended(key, t.next_item()))
            && let Some(mut tree) = self.trees.remove(&key)
            && let Ok(blocks) = tree.finish()
        {
            self.defer(chain, defs, blocks)?;
        }
        Ok(())
    }

    /// A handle of `track` that writes no summaries is made: the tree a resume rebuilt of it, whatever the piece
    /// kept, is none the run built.
    pub(crate) fn drop_rebuilt(&mut self, track: TrackNum) {
        self.plain.insert(track);
        self.unconfirmed.retain(|k| k.0 != track);
        self.trees.retain(|k, _| k.0 != track);
    }

    /// A chunk of `track` placed without a summary: the trees rebuilt at the resume of the track's tiles that no
    /// kept block confirms are dropped, as the mux didn't build them.
    pub(crate) fn plain(&mut self, track: TrackNum) {
        let trees = &mut self.trees;
        self.unconfirmed.retain(|k| {
            let ours = k.0 == track;
            if ours {
                trees.remove(k);
            }
            !ours
        });
    }

    /// Defer the summary blocks `blocks` into the piece, but those the piece kept at a resume.
    fn defer<T: PieceStore>(
        &mut self,
        chain: &mut PieceChain<T>,
        defs: &Definitions,
        blocks: Vec<Vec<u8>>,
    ) -> Result<(), WriteError<T::Error>> {
        for b in blocks {
            let kept = self.kept.take(&b);
            if !kept {
                chain.defer_block(defs, b)?;
            }
        }
        Ok(())
    }

    /// Go on in piece `seq`: what a resume kept of another piece no longer counts.
    fn enter(&mut self, seq: u64) {
        if self.seq != seq {
            self.kept.clear();
            self.unconfirmed.clear();
        }
        self.seq = seq;
    }

    /// End every tree: their last blocks deferred into the piece. Before every cut and the close.
    pub(crate) fn end<T: PieceStore>(
        &mut self,
        chain: &mut PieceChain<T>,
        defs: &Definitions,
    ) -> Result<Vec<BuildError>, WriteError<T::Error>> {
        let mut refused = Vec::new();
        for (_, mut tree) in std::mem::take(&mut self.trees) {
            match tree.finish() {
                Ok(blocks) => self.defer(chain, defs, blocks)?,
                Err(e) => refused.push(e),
            }
        }
        self.enter(chain.seq());
        Ok(refused)
    }

    /// Add the summary of the chunk `head`, just placed.
    ///
    /// The trees are of one piece. The mux ends them before each cut it makes; a cut the chain made inside a write
    /// (a piece out of room for its state entries) ends them here, their last blocks then in the next piece.
    pub(crate) fn add<T: PieceStore>(
        &mut self,
        chain: &mut PieceChain<T>,
        defs: &Definitions,
        head: &ChunkHead,
        summary: ChunkSummary,
    ) -> Result<Added, WriteError<T::Error>> {
        if self.seq != chain.seq() && !self.trees.is_empty() {
            self.end(chain, defs)?;
        }
        self.enter(chain.seq());
        let track = (head.track_number, head.tile);
        self.unconfirmed.remove(&track);
        // leaves of other items than the chunk's: refused before anything goes into the tree, which ends here
        if !summary.covers(head) {
            if let Some(mut tree) = self.trees.remove(&track)
                && let Ok(blocks) = tree.finish()
            {
                self.defer(chain, defs, blocks)?;
            }
            return Ok(Added::Refused);
        }
        // a gap in the items (a chunk dropped) ends the tile's tree: the next one starts past it
        if self
            .trees
            .get(&track)
            .is_some_and(|t| t.next_item() != head.first_item)
            && let Some(mut tree) = self.trees.remove(&track)
        {
            match tree.finish() {
                Ok(blocks) => self.defer(chain, defs, blocks)?,
                Err(_) => return Ok(Added::Refused),
            }
        }
        let r = self.grow(head, summary);
        let blocks = match (r, self.trees.get_mut(&track)) {
            (Ok(()), Some(tree)) => tree.take_blocks(),
            (Ok(()), None) => Vec::new(),
            (Err(_), _) => {
                self.trees.remove(&track);
                return Ok(Added::Refused);
            }
        };
        self.defer(chain, defs, blocks)?;
        Ok(Added::Done)
    }

    /// Put the leaves of the chunk `head` into its track's or tile's tree, started at the chunk when the piece has
    /// none.
    fn grow(&mut self, head: &ChunkHead, summary: ChunkSummary) -> Result<(), BuildError> {
        let track = head.track_number;
        let key = (track, head.tile);
        let block_bytes = self.block_bytes.get(&track).copied();
        // a tree a resume rebuilds goes on in the size of the blocks the piece kept of it
        let kept = &self.kept;
        let sizes = |asked: &dyn Fn(u8) -> Option<u64>| -> Vec<(u8, u64)> {
            (0..=LEVEL_MAX)
                .filter_map(|l| Some((l, kept.block_nodes(key, l, head.first_item, asked(l)?)?)))
                .collect()
        };
        match summary {
            ChunkSummary::Events { fields, runs } => {
                let tree = match self.trees.entry(key) {
                    std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
                    std::collections::btree_map::Entry::Vacant(v) => {
                        let mut tree =
                            EventTree::new(head.track_id, track, fields, head.first_item);
                        if let Some(bytes) = block_bytes {
                            tree.set_max_block_bytes(bytes.lowest);
                            let lowest = tree.block_nodes(0);
                            tree.set_max_block_bytes(bytes.above);
                            if let Some(nodes) = lowest {
                                tree.set_block_nodes(0, nodes)?;
                            }
                        }
                        for (level, nodes) in sizes(&|l| tree.block_nodes(l)) {
                            tree.set_block_nodes(level, nodes)?;
                        }
                        v.insert(Tree::Events(tree))
                    }
                };
                let Tree::Events(tree) = tree else {
                    return Err(BuildError::Invalid("an events chunk on a series tree"));
                };
                for (first, run) in runs {
                    if first != tree.next_item() {
                        return Err(BuildError::Invalid("a run out of order"));
                    }
                    tree.push_run(run)?;
                }
            }
            ChunkSummary::Series {
                shape,
                period,
                spec,
                leaves,
                tile,
                tile_cells,
            } => {
                let grid = head
                    .grid
                    .ok_or(BuildError::Invalid("a series chunk without a grid"))?;
                if tile != head.tile {
                    return Err(BuildError::Invalid(
                        "leaves of another tile than the chunk's",
                    ));
                }
                let tree = match self.trees.entry(key) {
                    std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
                    std::collections::btree_map::Entry::Vacant(v) => {
                        let start = SeriesStart {
                            track_id: head.track_id,
                            track_number: track,
                            shape,
                            first_item: head.first_item,
                            grid,
                            period,
                            tile,
                            tile_cells,
                        };
                        let mut tree = Box::new(SeriesTree::new(start, spec)?);
                        if let Some(bytes) = block_bytes {
                            tree.set_max_block_bytes(bytes.lowest);
                            let lowest = tree.block_nodes(0);
                            tree.set_max_block_bytes(bytes.above);
                            if let Some(nodes) = lowest {
                                tree.set_block_nodes(0, nodes)?;
                            }
                        }
                        for (level, nodes) in sizes(&|l| tree.block_nodes(l)) {
                            tree.set_block_nodes(level, nodes)?;
                        }
                        v.insert(Tree::Series(tree))
                    }
                };
                let Tree::Series(tree) = tree else {
                    return Err(BuildError::Invalid("a series chunk on an events tree"));
                };
                tree.set_grid(grid)?;
                tree.samples(u64::from(head.count))?;
                for leaf in leaves {
                    tree.push_leaf(leaf)?;
                }
            }
        }
        Ok(())
    }
}

/// The block of entry `e` of the piece `sink` writes, read back into `buf`; None when its length is no block's.
fn read_block<S: TapeSink>(
    sink: &S,
    e: &IndexEntry,
    buf: &mut Vec<u8>,
) -> Result<Option<()>, S::Error> {
    // the resume walked the block whole: its length is a block's
    let Ok(len) = FromFile::new(e.len).at_most(MAX_BLOCK_LEN) else {
        return Ok(None);
    };
    buf.clear();
    buf.resize(len, 0);
    sink.read_at(e.offset, buf)?;
    Ok(Some(()))
}

/// The chunk of entry `e` of the piece `sink` writes, read back into `buf`, and its summary as its handle computed
/// it; None for a block that doesn't read as a chunk of a track `defs` holds with summaries.
fn read_back<S: TapeSink>(
    sink: &S,
    defs: &Definitions,
    e: &IndexEntry,
    buf: &mut Vec<u8>,
) -> Result<Option<(ChunkHead, ChunkSummary)>, S::Error> {
    if read_block(sink, e, buf)?.is_none() {
        return Ok(None);
    }
    let Some(chunk) = Block::read(buf).ok().and_then(|b| b.chunk()) else {
        return Ok(None);
    };
    let head = chunk.head();
    let Some(bytes) = defs.get(&Slot::Track {
        number: head.track_number,
    }) else {
        return Ok(None);
    };
    let Ok(Describe::Track(def)) = Describe::from_ww_bytes(bytes) else {
        return Ok(None);
    };
    if def.id() != head.track_id {
        return Ok(None);
    }
    let summary = match head.kind {
        BlockKind::Events => crate::events::read_summary(&def, &chunk),
        _ => crate::grid::read_summary(&def, &chunk),
    };
    Ok(summary.map(|s| (head, s)))
}
