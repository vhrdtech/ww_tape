//! The directory of a final index: one row per list of entries ([TrackList]), and a list's entries read from its
//! bytes.
//!
//! A track's entries are cut into lists by block kind, summary tree and level ([ListKey]), so a reader of one
//! level of a summary tree reads that list's page rows and pages, and none of the track's chunks.

use core::cmp::Ordering;

use crate::{BlockKind, CRC, TrackId};

use super::{
    IndexBlock, IndexEntry, IndexError, LIST_LEN, STATE_TRACK_ID, TRACK_STRETCHES, checked_entries,
    u32_len,
};

/// What one list of a final index holds of its track: the entries of one block kind, summary tree and level.
///
/// The key compares as its three bytes, kind first. A state record's entry holds its slot where another holds its
/// level: every state record of one block kind is in the list of level 0, in file order.
#[derive(Copy, Clone, Debug, Eq)]
pub struct ListKey {
    /// The block kind of its entries.
    pub kind: BlockKind,
    /// A summary block's tree, else 0.
    pub tree: u8,
    /// A summary block's level, a grid chunk's overview level, else 0.
    pub level: u8,
}

impl ListKey {
    /// The list of a series track's chunks of level 0, the one that states the track's stretches
    /// ([TrackList::stretches_known]).
    pub const SERIES: Self = Self {
        kind: BlockKind::Series,
        tree: 0,
        level: 0,
    };

    /// The list of entry `e`.
    pub fn of(e: &IndexEntry) -> Self {
        Self {
            kind: e.kind,
            tree: e.tree,
            level: if e.track_id == STATE_TRACK_ID {
                0
            } else {
                e.level
            },
        }
    }

    /// The key as its directory row holds it: kind, tree, level.
    pub fn to_bytes(self) -> [u8; 3] {
        [self.kind.to_u8(), self.tree, self.level]
    }

    /// The key of the directory row bytes `b`.
    pub fn from_bytes([kind, tree, level]: [u8; 3]) -> Self {
        Self {
            kind: BlockKind::from_u8(kind),
            tree,
            level,
        }
    }

    /// Whether the list states its track's stretches: series chunks of level 0.
    pub fn is_stretched(self) -> bool {
        self == Self::SERIES
    }
}

impl PartialEq for ListKey {
    fn eq(&self, other: &Self) -> bool {
        self.to_bytes() == other.to_bytes()
    }
}

impl core::hash::Hash for ListKey {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.to_bytes().hash(state);
    }
}

impl Ord for ListKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.to_bytes().cmp(&other.to_bytes())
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

/// Where a row's key is: after the track id.
const KEY_AT: usize = 8;

impl TrackList {
    /// The list's directory order: track id, then key.
    pub fn order(&self) -> (TrackId, ListKey) {
        (self.track_id, self.key)
    }

    /// Whether entry `e` belongs to the list: its track and its key.
    pub fn holds(&self, e: &IndexEntry) -> bool {
        e.track_id == self.track_id && ListKey::of(e) == self.key
    }

    pub(super) fn decode(b: &[u8; LIST_LEN]) -> Self {
        // the key and a reserved byte take the third word; the words after it follow
        let (words, _) = b.as_chunks::<4>();
        let word = |i: usize| words.get(i).copied().map_or(0, u32::from_le_bytes);
        let id = b.first_chunk::<8>().copied().map_or(0, u64::from_le_bytes);
        let key = b
            .get(KEY_AT..)
            .and_then(<[u8]>::first_chunk::<3>)
            .copied()
            .unwrap_or_default();
        Self {
            track_id: TrackId::new(id),
            key: ListKey::from_bytes(key),
            first: word(3),
            count: word(4),
            crc: word(5),
            first_page: word(6),
            rows_crc: word(7),
            stretches_known: word(8) & TRACK_STRETCHES != 0,
            first_stretch: word(9),
            stretches: word(10),
            stretches_crc: word(11),
        }
    }

    pub(super) fn encode(&self) -> [u8; LIST_LEN] {
        let mut out = [0u8; LIST_LEN];
        let flags = if self.stretches_known {
            TRACK_STRETCHES
        } else {
            0
        };
        // the key, then a reserved byte, 0
        let [kind, tree, level] = self.key.to_bytes();
        let fields = self
            .track_id
            .get()
            .to_le_bytes()
            .into_iter()
            .chain([kind, tree, level, 0])
            .chain(self.first.to_le_bytes())
            .chain(self.count.to_le_bytes())
            .chain(self.crc.to_le_bytes())
            .chain(self.first_page.to_le_bytes())
            .chain(self.rows_crc.to_le_bytes())
            .chain(flags.to_le_bytes())
            .chain(self.first_stretch.to_le_bytes())
            .chain(self.stretches.to_le_bytes())
            .chain(self.stretches_crc.to_le_bytes());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        out
    }
}

impl<'b> IndexBlock<'b> {
    /// The directory of a final index: its lists, ascending track id, then key.
    pub fn lists(&self) -> impl Iterator<Item = TrackList> + 'b {
        self.dir.iter().map(TrackList::decode)
    }

    /// The lists of track `track_id`, ascending key, by binary search: none for a track this block doesn't list.
    pub fn track_lists(&self, track_id: TrackId) -> impl Iterator<Item = TrackList> + 'b {
        let id = |r: &[u8; LIST_LEN]| TrackList::decode(r).track_id;
        let from = self.dir.partition_point(|r| id(r) < track_id);
        let to = self.dir.partition_point(|r| id(r) <= track_id);
        self.dir
            .slice(from, to.max(from))
            .unwrap_or_default()
            .iter()
            .map(TrackList::decode)
    }

    /// The list of track `track_id` of key `key`, by binary search.
    pub fn list(&self, track_id: TrackId, key: ListKey) -> Option<TrackList> {
        let i = self
            .dir
            .find(&(track_id, key), |t| TrackList::decode(t).order())?;
        self.dir.get(i).map(TrackList::decode)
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
