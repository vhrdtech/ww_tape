//! Pages of a track's index entries: the rows of a piece's final index, read without an entry, and a page's entries
//! read alone; see [PageRow].

use alloc::vec::Vec;

use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, in_order, in_piece, wide};
use crate::chunk::u32_len;
use crate::index::{
    DEFAULT_PAGE_ENTRIES, IndexBlock, IndexEntry, IndexError, IndexKind, PageRow, TrackList,
};
use crate::{MAX_BLOCK_LEN, TrackId};

/// A page of one track's index entries in a piece: what its row says of them, and where they are.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IndexPage {
    /// The track whose entries the page holds.
    pub track_id: TrackId,
    /// The page's CRC and the bounds of its entries' items, ticks and range.
    pub row: PageRow,
    /// Entries in the page.
    pub count: usize,
    place: Place,
}

/// Where a page's entries are.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Place {
    /// In a final index block: the offset in the piece of its first entry, and the bytes of each entry.
    Final { at: u64, entry_len: usize },
    /// Among the entries the reader holds for the piece: the track's entry the page starts at.
    Held { first: usize },
}

impl<S: ByteSource> TapeReader<S> {
    /// The pages of track `track_id` in piece `i`: those of each final index block, its oldest block first, or of
    /// [DEFAULT_PAGE_ENTRIES] entries each for a piece whose entries a scan or its checkpoints gave, or whose final
    /// index was written before pages (its list read whole once).
    ///
    /// A closed piece reads only the heads of its final index blocks and the track's page rows in each. A range
    /// lookup keeps the pages whose rows hold it ([PageRow::holds_items], [PageRow::reaches_ticks]) and reads them
    /// with [Self::page_entries]: entries keep file order, so the rows, not the order, say where an item is.
    pub fn track_pages(&self, i: usize, track_id: TrackId) -> R<Vec<IndexPage>, S> {
        let p = self.piece(i)?;
        if let Some(e) = &p.entries {
            let track: Vec<_> = e
                .iter()
                .filter(|e| e.track_id == track_id)
                .copied()
                .collect();
            let per = u32_len(DEFAULT_PAGE_ENTRIES.get()).max(1);
            let pages = track.chunks(per).zip((0..).step_by(per));
            return Ok(pages
                .map(|(page, first)| IndexPage {
                    track_id,
                    row: PageRow::of_held(page),
                    count: page.len(),
                    place: Place::Held { first },
                })
                .collect());
        }
        let mut blocks = Vec::new();
        let mut at = p.close.as_ref().and_then(|(f, _)| f.final_index);
        while let Some(off) = at {
            let head = self.final_head(p, off)?;
            let ix = IndexBlock::read_head(&head).map_err(ReadError::Index)?;
            if ix.kind() != IndexKind::Final || ix.self_offset() != off {
                return Err(ReadError::Index(IndexError::BadHead));
            }
            let mut pages = Vec::new();
            if let Some(list) = ix.track(track_id)
                && ix.entries_per_page() == 0
            {
                pages = self.unpaged(p, off, &ix, &list)?;
            } else if let Some(list) = ix.track(track_id) {
                let (from, n) = ix.rows_range(&list);
                if n > MAX_BLOCK_LEN {
                    return Err(ReadError::Index(IndexError::BadHead));
                }
                let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
                let rows = ix.page_rows(&list, &bytes).map_err(ReadError::Index)?;
                for (k, row) in rows.enumerate() {
                    let (from, n, count) = ix
                        .page_range(&list, k)
                        .ok_or(ReadError::Index(IndexError::BadHead))?;
                    let at = off.saturating_add(wide(from));
                    in_piece(p, at, n)?;
                    let entry_len = ix.entry_len();
                    let place = Place::Final { at, entry_len };
                    pages.push(IndexPage {
                        track_id,
                        row,
                        count,
                        place,
                    });
                }
            }
            blocks.push(pages);
            at = ix.prev().filter(|p| *p < off);
        }
        Ok(blocks.into_iter().rev().flatten().collect())
    }

    /// The pages of `list` of the final index `ix` at `off` of piece `p`, written before pages: its entries read,
    /// checked by the list's CRC, and cut into pages of [DEFAULT_PAGE_ENTRIES], each row made of the bytes read.
    fn unpaged(
        &self,
        p: &PieceInfo,
        off: u64,
        ix: &IndexBlock<'_>,
        list: &TrackList,
    ) -> R<Vec<IndexPage>, S> {
        let (from, n) = ix.track_range(list);
        if n > MAX_BLOCK_LEN {
            return Err(ReadError::Index(IndexError::BadHead));
        }
        let at = off.saturating_add(wide(from));
        let bytes = self.read(in_piece(p, at, n)?, n)?;
        ix.track_entries(list, &bytes)
            .map_err(ReadError::Index)?
            .for_each(drop);
        let entry_len = ix.entry_len();
        let per = u32_len(DEFAULT_PAGE_ENTRIES.get()).max(1);
        let page_len = per.saturating_mul(entry_len);
        let mut first = at;
        let mut pages = Vec::new();
        for page in bytes.chunks(page_len.max(1)) {
            pages.push(IndexPage {
                track_id: list.track_id,
                row: PageRow::of_entries(page, entry_len),
                count: page.len().checked_div(entry_len).unwrap_or(0),
                place: Place::Final {
                    at: first,
                    entry_len,
                },
            });
            first = first.saturating_add(wide(page.len()));
        }
        Ok(pages)
    }

    /// The entries of `page` of piece `i` ([Self::track_pages]), in file order. A page of a final index is read
    /// alone and checked against its row: its CRC and every bound it states ([IndexError::BadEntries] else). Each
    /// entry is checked as [Self::entries] checks it, and lies within the piece.
    ///
    /// The range relation is checked over a whole track by [Self::track_entries], not within a page.
    pub fn page_entries(&self, i: usize, page: &IndexPage) -> R<Vec<IndexEntry>, S> {
        let p = self.piece(i)?;
        let bad = ReadError::Index(IndexError::BadEntries);
        let entries = match (page.place, &p.entries) {
            (Place::Final { at, entry_len }, None) => {
                let n = page.count.checked_mul(entry_len).ok_or(bad)?;
                // a page's entries lie in its index block
                if n > MAX_BLOCK_LEN {
                    return Err(ReadError::Index(IndexError::BadEntries));
                }
                let bytes = self.read(in_piece(p, at, n)?, n)?;
                crate::index::page_entries(page.row, entry_len, &bytes)
                    .map_err(ReadError::Index)?
                    .collect()
            }
            (Place::Held { first }, Some(e)) => {
                let track = e.iter().filter(|e| e.track_id == page.track_id);
                let held: Vec<_> = track.skip(first).take(page.count).copied().collect();
                if held.len() != page.count || PageRow::of_held(&held) != page.row {
                    return Err(bad);
                }
                held
            }
            _ => return Err(bad),
        };
        if entries.iter().any(|e| e.track_id != page.track_id) {
            return Err(ReadError::Index(IndexError::BadEntries));
        }
        in_order(p, entries)
    }
}
