//! The levels of a summary tree as a writer fills them: open nodes, batches of finished nodes, blocks to encode.

use super::{
    FANOUT_SHIFT, LEVEL_MAX, NODE_SHIFT_MAX, ScaleError, SummaryError, batch_nodes, level_shift,
    node_span,
};
use exact_units::Bytes;
use ww_tape::SeriesError;

/// Why a summary builder refuses its input or can't write a block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BuildError {
    /// The input breaks a rule of the tree: items out of order, a bad declaration, numbers past their type.
    Invalid(&'static str),
    /// Statistics at two scales can't be brought to one.
    Scale(ScaleError),
    /// A grid the series writer was handed breaks a rule of the series' timeline.
    Series(SeriesError),
    /// Samples handed to a series writer are not whole frames of `stride` scalars.
    PartialFrame {
        /// Scalars per frame: the channels times the scalars of one sample (2 for a complex element).
        stride: usize,
    },
    /// A summary block can't be written.
    Block(SummaryError),
}

impl core::fmt::Display for BuildError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "{what}"),
            Self::Scale(e) => write!(f, "{e}"),
            Self::Series(e) => write!(f, "{e}"),
            Self::PartialFrame { stride } => {
                write!(f, "samples are not whole frames of {stride} scalars")
            }
            Self::Block(e) => write!(f, "writing a summary block: {e}"),
        }
    }
}

impl core::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        // the wrapped error's text is in this one's: its source comes next
        match self {
            Self::Scale(e) => e.source(),
            Self::Block(e) => e.source(),
            Self::Invalid(_) | Self::Series(_) | Self::PartialFrame { .. } => None,
        }
    }
}

impl From<SummaryError> for BuildError {
    fn from(e: SummaryError) -> Self {
        Self::Block(e)
    }
}

/// A node that merges with the node right after it.
pub(super) trait LevelNode: Clone {
    /// Merge `next` (`next_items` items) into this node (`items` items).
    fn merge(&mut self, next: &Self, items: u64, next_items: u64) -> Result<(), BuildError>;
}

/// A batch of consecutive nodes of one level, ready to encode as a block.
pub(super) struct Output<N> {
    pub level: u8,
    pub first_item: u64,
    pub items: u64,
    pub nodes: Vec<N>,
}

struct Level<N> {
    /// The node being merged from its children: number, node, items so far
    open: Option<(u64, N, u64)>,
    /// Finished nodes not yet in a block
    batch: Vec<N>,
    batch_first: u64,
    /// Nodes finished at this level
    total: u64,
}

impl<N> Level<N> {
    const fn new() -> Self {
        Self {
            open: None,
            batch: Vec::new(),
            batch_first: 0,
            total: 0,
        }
    }
}

/// Levels 0 and up of one track's tree.
pub(super) struct Levels<N> {
    origin: u64,
    base_shift: u8,
    /// Nodes per block of each level 0 to [LEVEL_MAX], a power of two
    batches: Vec<u64>,
    levels: Vec<Level<N>>,
    out: Vec<Output<N>>,
}

/// A level or node number past what the tree holds: the writer's own bookkeeping, never reached from good input.
const NO_NODE: BuildError = BuildError::Invalid("a level or node outside the tree");

impl<N: LevelNode> Levels<N> {
    /// Levels of a tree whose first item is `origin` and whose level-0 nodes hold `2^base_shift` items, a node of
    /// `2^shift` items taking `node_len(shift)` bytes in a block of at most `max_block_bytes`.
    pub fn new(
        origin: u64,
        base_shift: u8,
        node_len: impl Fn(u8) -> usize,
        max_block_bytes: usize,
    ) -> Self {
        let batches = (0..=LEVEL_MAX)
            .map(|level| {
                // a level whose shift passes a u8 holds no node: its batch is never used
                let shift = level_shift(base_shift, level).unwrap_or(u8::MAX);
                batch_nodes(node_len(shift), max_block_bytes)
            })
            .collect();
        Self {
            origin,
            base_shift,
            batches,
            levels: Vec::new(),
            out: Vec::new(),
        }
    }

    /// Nodes per block of `level`, a power of two; None past the last level.
    pub fn batch(&self, level: u8) -> Option<u64> {
        self.batches.get(usize::from(level)).copied()
    }

    /// Put `nodes` nodes, a power of two, in each block of `level`, before the first node.
    pub fn set_batch(&mut self, level: u8, nodes: u64) -> Result<(), BuildError> {
        if !self.levels.is_empty() {
            return Err(BuildError::Invalid(
                "the nodes per block change before the first item only",
            ));
        }
        if !nodes.is_power_of_two() {
            return Err(BuildError::Invalid(
                "the nodes per block are a power of two",
            ));
        }
        *self.batches.get_mut(usize::from(level)).ok_or(NO_NODE)? = nodes;
        Ok(())
    }

    /// Log2 of the items in a node of `level`.
    pub fn shift(&self, level: u8) -> Result<u8, BuildError> {
        level_shift(self.base_shift, level).ok_or(NO_NODE)
    }

    /// First item and items of node `idx` of `level` among items `[origin, end)`.
    fn span(&self, level: u8, idx: u64, end: u64) -> Result<(u64, u64), BuildError> {
        let count = end.checked_sub(self.origin).ok_or(NO_NODE)?;
        node_span(idx, self.shift(level)?, self.origin, count).ok_or(NO_NODE)
    }

    /// Level `level`, added with the levels below it when new.
    fn level_mut(&mut self, level: u8) -> Result<&mut Level<N>, BuildError> {
        if level > LEVEL_MAX {
            return Err(NO_NODE);
        }
        let l = usize::from(level);
        if self.levels.len() <= l {
            self.levels
                .resize_with(l.checked_add(1).ok_or(NO_NODE)?, Level::new);
        }
        self.levels.get_mut(l).ok_or(NO_NODE)
    }

    /// Hand in node `idx` of `level`, finished (or the last, partial, at the end); `end` is one past the last item
    /// seen. Merges it into its parent and finishes the parent with its last child.
    pub fn push(&mut self, level: u8, idx: u64, node: N, end: u64) -> Result<(), BuildError> {
        let (_, items) = self.span(level, idx, end)?;
        // a parent only while its nodes hold at most 2^NODE_SHIFT_MAX items
        let parent_level = level
            .checked_add(1)
            .filter(|p| self.shift(*p).is_ok_and(|s| s <= NODE_SHIFT_MAX));
        let batch = *self.batches.get(usize::from(level)).ok_or(NO_NODE)?;
        let p = idx >> FANOUT_SHIFT;
        // the node merges into its parent by reference before it moves into its batch: only a parent's first child is
        // copied, to start the parent
        if let Some(parent_level) = parent_level {
            let up = self.level_mut(parent_level)?;
            match &mut up.open {
                Some((pidx, open, n)) => {
                    debug_assert_eq!(*pidx, p, "children arrive in order");
                    open.merge(&node, *n, items)?;
                    *n = n.checked_add(items).ok_or(NO_NODE)?;
                }
                slot @ None => *slot = Some((p, node.clone(), items)),
            }
        }
        let lv = self.level_mut(level)?;
        if lv.batch.is_empty() {
            lv.batch_first = idx;
        }
        lv.total = lv.total.checked_add(1).ok_or(NO_NODE)?;
        lv.batch.push(node);
        let next = idx.checked_add(1).ok_or(NO_NODE)?;
        if next.is_multiple_of(batch) {
            self.emit(level, end)?;
        }
        if let Some(parent_level) = parent_level
            && next.is_multiple_of(1 << FANOUT_SHIFT)
            && let Some((p, open, _)) = self.level_mut(parent_level)?.open.take()
        {
            self.push(parent_level, p, open, end)?;
        }
        Ok(())
    }

    /// The batch of `level` as a block to encode.
    fn emit(&mut self, level: u8, end: u64) -> Result<(), BuildError> {
        let lv = self.level_mut(level)?;
        let nodes = core::mem::take(&mut lv.batch);
        let first = lv.batch_first;
        let last = u64::try_from(nodes.len())
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| first.checked_add(n))
            .ok_or(NO_NODE)?;
        let (first_item, _) = self.span(level, first, end)?;
        let (last_from, last_items) = self.span(level, last, end)?;
        let items = last_from
            .checked_add(last_items)
            .and_then(|to| to.checked_sub(first_item))
            .ok_or(NO_NODE)?;
        self.out.push(Output {
            level,
            first_item,
            items,
            nodes,
        });
        Ok(())
    }

    /// Finish every level at `end` (the level-0 node holding the last item already handed in): the open nodes go in
    /// as partial nodes, every batch becomes a block, up to the first level with a single node.
    pub fn finish(&mut self, end: u64) -> Result<(), BuildError> {
        let mut level = 0u8;
        while usize::from(level) < self.levels.len() {
            if let Some((p, open, _)) = self.level_mut(level)?.open.take() {
                self.push(level, p, open, end)?;
            }
            if !self.level_mut(level)?.batch.is_empty() {
                self.emit(level, end)?;
            }
            if self.level_mut(level)?.total <= 1 {
                break;
            }
            level = level.checked_add(1).ok_or(NO_NODE)?;
        }
        self.levels.truncate(usize::from(level).saturating_add(1));
        for lv in &mut self.levels {
            lv.open = None;
        }
        Ok(())
    }

    /// Blocks to encode, oldest first.
    pub fn take_output(&mut self) -> Vec<Output<N>> {
        core::mem::take(&mut self.out)
    }

    /// Nodes of `level` not in a block yet, then its open node (partial): the first one's number and the nodes.
    pub fn pending(&self, level: u8) -> (u64, Vec<N>) {
        let Some(lv) = self.levels.get(usize::from(level)) else {
            return (0, Vec::new());
        };
        let mut nodes = lv.batch.clone();
        let mut first = lv.batch_first;
        if let Some((p, open, _)) = &lv.open {
            if nodes.is_empty() {
                first = *p;
            }
            nodes.push(open.clone());
        }
        (first, nodes)
    }
}

/// The most bytes of the summary blocks of a track.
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
