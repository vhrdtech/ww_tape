//! The directory of a final index: one row per list of entries ([TrackList]), and a list's entries read from its
//! bytes.

use crate::{CRC, TrackId};

use super::{IndexBlock, IndexEntry, IndexError, TRACK_LEN, TRACK_STRETCHES, u32_len};

/// One track of a final index's directory.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrackList {
    pub track_id: TrackId,
    /// Index of its first entry in the block.
    pub first: u32,
    pub count: u32,
    /// CRC-32C of its entries' bytes.
    pub crc: u32,
    /// Index of its first page among the block's page rows.
    pub first_page: u32,
    /// CRC-32C of its page rows' bytes.
    pub rows_crc: u32,
    /// The list states the stretches of its series chunks of level 0 ([StretchRow]): all of them, none for a track
    /// of no such chunk. False where its writer didn't know them all.
    pub stretches_known: bool,
    /// Index of its first stretch among the block's stretch rows.
    pub first_stretch: u32,
    /// Its stretch rows: none where [Self::stretches_known] is false.
    pub stretches: u32,
    /// CRC-32C of its stretch rows' bytes.
    pub stretches_crc: u32,
}

impl TrackList {
    pub(super) fn decode(b: &[u8; TRACK_LEN]) -> Self {
        let (words, _) = b.as_chunks::<4>();
        let word = |i: usize| words.get(i).copied().map_or(0, u32::from_le_bytes);
        let id = b.first_chunk::<8>().copied().map_or(0, u64::from_le_bytes);
        Self {
            track_id: TrackId::new(id),
            first: word(2),
            count: word(3),
            crc: word(4),
            first_page: word(5),
            rows_crc: word(6),
            stretches_known: word(7) & TRACK_STRETCHES != 0,
            first_stretch: word(8),
            stretches: word(9),
            stretches_crc: word(10),
        }
    }

    pub(super) fn encode(&self) -> [u8; TRACK_LEN] {
        let mut out = [0u8; TRACK_LEN];
        let flags = if self.stretches_known {
            TRACK_STRETCHES
        } else {
            0
        };
        let fields = self
            .track_id
            .get()
            .to_le_bytes()
            .into_iter()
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
    /// The directory of a final index, ascending track id.
    pub fn tracks(&self) -> impl Iterator<Item = TrackList> + 'b {
        self.dir.iter().map(TrackList::decode)
    }

    /// The directory entry of `track_id`, by binary search.
    pub fn track(&self, track_id: TrackId) -> Option<TrackList> {
        let i = self
            .dir
            .find(&track_id, |t| TrackList::decode(t).track_id)?;
        self.dir.get(i).map(TrackList::decode)
    }

    /// Where `list`'s entries are in the block: offset and length in bytes. A list of this block's directory is
    /// within its entries; the range of any other list saturates past the block, and [Self::track_entries] refuses
    /// it.
    pub fn track_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first)
                .saturating_mul(self.entry_len)
                .saturating_add(self.entries_at),
            u32_len(list.count).saturating_mul(self.entry_len),
        )
    }

    /// The entries of `list` from their bytes ([Self::track_range]), checked against the list's CRC and the block's
    /// entry count, each checked as [Self::read] checks it, in file order ([IndexError::BadEntries] for entries that
    /// name one block twice or blocks that overlap).
    pub fn track_entries<'e>(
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
        let (_, n) = self.track_range(list);
        if bytes.len() != n || CRC.checksum(bytes) != list.crc {
            return Err(IndexError::BadEntries);
        }
        self.checked_entries(bytes)
    }
}
