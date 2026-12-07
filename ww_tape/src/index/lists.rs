//! The directory of a final index: one row per list of entries ([TrackList]), and a list's entries read from its
//! bytes.
//!
//! A track's entries are cut into lists by block kind, summary tree and level ([ListKey]), so a reader of one
//! level of a summary tree reads that list's page rows and pages, and none of the track's chunks. The state records
//! are cut by what they are of as well ([ListKey::state_track]): the definitions, and each state track's puts.

use core::cmp::Ordering;

use crate::{BlockKind, CRC, TrackId};

use zerocopy::little_endian::{U32, U64};

use super::wire::ListLayout;
use super::{
    IndexBlock, IndexEntry, IndexError, STATE_TRACK_ID, TRACK_STRETCHES, checked_entries, u32_len,
};

/// What one list of a final index holds of its track: the entries of one block kind, summary tree and level, and
/// of a state record's entry what it is of.
///
/// The key compares as its state track, then its three bytes, kind first: the lists of one state track's puts lie
/// next to each other. A state record's entry holds its slot where another holds its level: every state record of
/// one block kind and state track is in the list of level 0, in file order.
#[derive(Copy, Clone, Debug, Eq)]
pub struct ListKey {
    /// The block kind of its entries.
    pub kind: BlockKind,
    /// A summary block's tree, else 0.
    pub tree: u8,
    /// A summary block's level, a grid chunk's overview level, else 0.
    pub level: u8,
    /// A state record's list ([STATE_TRACK_ID]): the number of the state track whose puts it holds, 0 for the
    /// definitions. 0 in every other list.
    pub state_track: u32,
}

impl ListKey {
    /// The list of a series track's chunks of level 0, the one that states the track's stretches
    /// ([TrackList::stretches_known]).
    pub const SERIES: Self = Self {
        kind: BlockKind::Series,
        tree: 0,
        level: 0,
        state_track: 0,
    };

    /// The list of entry `e`.
    pub fn of(e: &IndexEntry) -> Self {
        let state = e.track_id == STATE_TRACK_ID;
        Self {
            kind: e.kind,
            tree: e.tree,
            level: if state { 0 } else { e.level },
            // a state record of slot 0 is a state track's put, numbered at bytes 24..28; any other a definition
            state_track: if state && e.kind.holds_records() && e.level == 0 {
                e.number
            } else {
                0
            },
        }
    }

    /// The key as its directory row holds it: kind, tree, level, then the state track.
    pub fn to_bytes(self) -> [u8; 7] {
        let [a, b, c, d] = self.state_track.to_le_bytes();
        [self.kind.to_u8(), self.tree, self.level, a, b, c, d]
    }

    /// The key of the directory row bytes `b`.
    pub fn from_bytes([kind, tree, level, a, b, c, d]: [u8; 7]) -> Self {
        Self {
            kind: BlockKind::from_u8(kind),
            tree,
            level,
            state_track: u32::from_le_bytes([a, b, c, d]),
        }
    }

    /// Whether the list holds state records ([STATE_TRACK_ID]) of the state track numbered `n`, or the definitions
    /// for 0: the lists of one state track, whatever block kind.
    pub fn is_state_track(self, n: u32) -> bool {
        self.kind.holds_records() && self.state_track == n
    }

    /// What orders keys: the state track, then kind, tree and level.
    fn order(self) -> (u32, [u8; 3]) {
        (self.state_track, [self.kind.to_u8(), self.tree, self.level])
    }

    /// Whether the list states its track's stretches: series chunks of level 0.
    pub fn is_stretched(self) -> bool {
        self == Self::SERIES
    }
}

impl PartialEq for ListKey {
    fn eq(&self, other: &Self) -> bool {
        self.order() == other.order()
    }
}

impl core::hash::Hash for ListKey {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.order().hash(state);
    }
}

impl Ord for ListKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order().cmp(&other.order())
    }
}

impl PartialOrd for ListKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// One list of a final index's directory: the entries of one track of one [ListKey], in file order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrackList {
    pub track_id: TrackId,
    /// The kind, tree and level of its entries.
    pub key: ListKey,
    /// Index of its first entry in the block.
    pub first: u32,
    pub count: u32,
    /// CRC-32C of its entries' bytes.
    pub crc: u32,
    /// Index of its first page among the block's page rows.
    pub first_page: u32,
    /// CRC-32C of its page rows' bytes.
    pub rows_crc: u32,
    /// The list states the stretches of its series chunks of level 0 ([StretchRow](super::StretchRow)): all of them
    /// in a list of [ListKey::SERIES], none in another. False where its writer didn't know them all.
    pub stretches_known: bool,
    /// Index of its first stretch among the block's stretch rows.
    pub first_stretch: u32,
    /// Its stretch rows: none where [Self::stretches_known] is false.
    pub stretches: u32,
    /// CRC-32C of its stretch rows' bytes.
    pub stretches_crc: u32,
}

impl TrackList {
    /// The list's directory order: track id, then key.
    pub fn order(&self) -> (TrackId, ListKey) {
        (self.track_id, self.key)
    }

    /// Whether entry `e` belongs to the list: its track and its key.
    pub fn holds(&self, e: &IndexEntry) -> bool {
        e.track_id == self.track_id && ListKey::of(e) == self.key
    }

    pub(super) fn of_layout(b: &ListLayout) -> Self {
        Self {
            track_id: TrackId::new(b.track_id.get()),
            key: ListKey {
                kind: BlockKind::from_u8(b.kind),
                tree: b.tree,
                level: b.level,
                state_track: b.state_track.get(),
            },
            first: b.first.get(),
            count: b.count.get(),
            crc: b.crc.get(),
            first_page: b.first_page.get(),
            rows_crc: b.rows_crc.get(),
            stretches_known: b.flags.get() & TRACK_STRETCHES != 0,
            first_stretch: b.first_stretch.get(),
            stretches: b.stretches.get(),
            stretches_crc: b.stretches_crc.get(),
        }
    }

    pub(super) fn layout(&self) -> ListLayout {
        let flags = if self.stretches_known {
            TRACK_STRETCHES
        } else {
            0
        };
        ListLayout {
            track_id: U64::new(self.track_id.get()),
            kind: self.key.kind.to_u8(),
            tree: self.key.tree,
            level: self.key.level,
            reserved: 0,
            state_track: U32::new(self.key.state_track),
            first: U32::new(self.first),
            count: U32::new(self.count),
            crc: U32::new(self.crc),
            first_page: U32::new(self.first_page),
            rows_crc: U32::new(self.rows_crc),
            flags: U32::new(flags),
            first_stretch: U32::new(self.first_stretch),
            stretches: U32::new(self.stretches),
            stretches_crc: U32::new(self.stretches_crc),
        }
    }
}

impl<'b> IndexBlock<'b> {
    /// The directory of a final index: its lists, ascending track id, then key.
    pub fn lists(&self) -> impl Iterator<Item = TrackList> + 'b {
        self.dir.iter().map(TrackList::of_layout)
    }

    /// The lists of track `track_id`, ascending key, by binary search: none for a track this block doesn't list.
    pub fn track_lists(&self, track_id: TrackId) -> impl Iterator<Item = TrackList> + 'b {
        let id = |r: &ListLayout| TrackId::new(r.track_id.get());
        let from = self.dir.partition_point(|r| id(r) < track_id);
        let to = self.dir.partition_point(|r| id(r) <= track_id);
        self.dir
            .slice(from, to.max(from))
            .unwrap_or_default()
            .iter()
            .map(TrackList::of_layout)
    }

    /// The lists of the state records of state track `n` ([ListKey::state_track], 0: the definitions), ascending key,
    /// by binary search: one per block kind its records are in.
    pub fn state_lists(&self, n: u32) -> impl Iterator<Item = TrackList> + 'b {
        let at = |r: &ListLayout| (TrackId::new(r.track_id.get()), r.state_track.get());
        let from = self.dir.partition_point(|r| at(r) < (STATE_TRACK_ID, n));
        let to = self.dir.partition_point(|r| at(r) <= (STATE_TRACK_ID, n));
        self.dir
            .slice(from, to.max(from))
            .unwrap_or_default()
            .iter()
            .map(TrackList::of_layout)
            .filter(move |t| t.key.is_state_track(n))
    }

    /// The list of track `track_id` of key `key`, by binary search.
    pub fn list(&self, track_id: TrackId, key: ListKey) -> Option<TrackList> {
        let i = self
            .dir
            .find(&(track_id, key), |t| TrackList::of_layout(t).order())?;
        self.dir.get(i).map(TrackList::of_layout)
    }

    /// Where `list`'s entries are in the block: offset and length in bytes. A list of this block's directory is
    /// within its entries; the range of any other list saturates past the block, and [Self::list_entries] refuses
    /// it.
    pub fn list_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first)
                .saturating_mul(self.entry_len)
                .saturating_add(self.entries_at),
            u32_len(list.count).saturating_mul(self.entry_len),
        )
    }

    /// The entries of `list` from their bytes ([Self::list_range]), checked against the list's CRC and the block's
    /// entry count, each checked as [Self::read] checks it, of the list's track and key, in file order
    /// ([IndexError::BadEntries] for entries that name one block twice or blocks that overlap).
    pub fn list_entries<'e>(
        &self,
        list: &TrackList,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = IndexEntry> + 'e, IndexError> {
        let first = crate::FromFile::new(list.first).within(self.entries)?;
        let count = crate::FromFile::new(list.count).within(self.entries)?;
        if first
            .checked_add(count)
            .is_none_or(|end| end > self.entries)
        {
            return Err(IndexError::BadEntries);
        }
        let (_, n) = self.list_range(list);
        if bytes.len() != n || CRC.checksum(bytes) != list.crc {
            return Err(IndexError::BadEntries);
        }
        checked_entries(bytes, self.entry_len, list.order())
    }
}
