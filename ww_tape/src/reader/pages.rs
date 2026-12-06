//! Pages of a track's index entries: the rows of a piece's final index, read without an entry, and a page's entries
//! read alone; see [PageRow].

use alloc::vec::Vec;

use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, in_order, in_piece, wide};
use crate::chunk::u32_len;
use crate::index::{
    DEFAULT_PAGE_ENTRIES, IndexBlock, IndexEntry, IndexError, IndexKind, PageRow, TrackList,
};
use crate::{BlockError, MAX_BLOCK_LEN, TrackId};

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

impl IndexPage {
    /// Where the entries of a page of a final index are: their offset in the piece and their bytes. None for a page
    /// of the entries a scan or the checkpoints gave, which the piece holds in memory.
    ///
    /// A page whose entries fail their row ([IndexError::BadEntries] from [Self::read_entries]) names its bytes as
    /// damage with this.
    pub fn span(&self) -> Option<(u64, u64)> {
        match self.place {
            Place::Final { at, entry_len } => Some((at, wide(self.count.checked_mul(entry_len)?))),
            Place::Held { .. } => None,
        }
    }

    /// The entries of the page in `piece` of `src`, as [TapeReader::pieces] gives the piece and
    /// [TapeReader::track_pages] or [TapeReader::piece_pages] the page, in file order. It reads without a reader, so
    /// a page can be fetched long after the reader that listed it is gone.
    ///
    /// A page of a final index is read alone and checked against its row: its CRC and every bound it states
    /// ([IndexError::BadEntries] else). Each entry is checked as [TapeReader::entries] checks it, and lies within the
    /// piece. A page of another piece or track is refused. The range relation is checked over a whole track by
    /// [TapeReader::track_entries], not within a page; [in_file_order](crate::index::in_file_order) checks the
    /// entries of several pages merged.
    pub fn read_entries<S: ByteSource + ?Sized>(
        &self,
        src: &S,
        piece: &PieceInfo,
    ) -> Result<Vec<IndexEntry>, ReadError<S::Error>> {
        piece.readable()?;
        let bad = ReadError::Index(IndexError::BadEntries);
        let entries = match (self.place, &piece.entries) {
            (Place::Final { at, entry_len }, None) => {
                let n = self.count.checked_mul(entry_len).ok_or(bad)?;
                // a page's entries lie in its index block
                if n > MAX_BLOCK_LEN {
                    return Err(ReadError::Index(IndexError::BadEntries));
                }
                let bytes = read_at(src, in_piece(piece, at, n)?, n)?;
                crate::index::page_entries(self.row, entry_len, &bytes)
                    .map_err(ReadError::Index)?
                    .collect()
            }
            (Place::Held { first }, Some(e)) => {
                let track = e.iter().filter(|e| e.track_id == self.track_id);
                let held: Vec<_> = track.skip(first).take(self.count).copied().collect();
                if held.len() != self.count || PageRow::of_held(&held) != self.row {
                    return Err(bad);
                }
                held
            }
            _ => return Err(bad),
        };
        if entries.iter().any(|e| e.track_id != self.track_id) {
            return Err(ReadError::Index(IndexError::BadEntries));
        }
        in_order(piece, entries)
    }
}

/// `n` bytes at `offset` of `src`, at most [MAX_BLOCK_LEN] and within its start and size.
fn read_at<S: ByteSource + ?Sized>(
    src: &S,
    offset: u64,
    n: usize,
) -> Result<Vec<u8>, ReadError<S::Error>> {
    let start = src.start().map_err(ReadError::Source)?;
    let size = src.size().map_err(ReadError::Source)?;
    let within = offset >= start && offset.checked_add(wide(n)).is_some_and(|end| end <= size);
    if n > MAX_BLOCK_LEN || !within {
        return Err(ReadError::Block {
            offset,
            error: BlockError::Short { needed: n },
        });
    }
    let mut buf = alloc::vec![0u8; n];
    src.read_at(offset, &mut buf).map_err(ReadError::Source)?;
    Ok(buf)
}

impl<S: ByteSource> TapeReader<S> {
    /// The pages of track `track_id` in piece `i`: those of each final index block, its oldest block first, or of
    /// [DEFAULT_PAGE_ENTRIES] entries each for a piece whose entries a scan or its checkpoints gave.
    ///
    /// A closed piece reads only the heads of its final index blocks and the track's page rows in each. A range
    /// lookup keeps the pages whose rows hold it ([PageRow::holds_items], [PageRow::reaches_ticks]) and reads them
    /// with [Self::page_entries]: entries keep file order, so the rows, not the order, say where an item is.
    pub fn track_pages(&self, i: usize, track_id: TrackId) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Some(track_id))
    }

    /// The pages of every track in piece `i`, as [Self::track_pages] gives each: of a final index, its oldest block
    /// first and each block's tracks by ascending id; else by ascending track id.
    ///
    /// A closed piece reads each final index block's head and its page rows, once each, and no entry: a page row
    /// that fails its list's CRC fails the call.
    pub fn piece_pages(&self, i: usize) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, None)
    }

    /// The pages of track `track_id` in piece `i`, or of every track for None.
    fn pages_of(&self, i: usize, track_id: Option<TrackId>) -> R<Vec<IndexPage>, S> {
        let p = self.piece(i)?;
        if let Some(e) = &p.entries {
            return Ok(held_pages(e, track_id));
        }
        let blocks = self.final_heads(p, |off, ix| {
            let lists: Vec<TrackList> = match track_id {
                Some(id) => ix.track(id).into_iter().collect(),
                None => ix.tracks().collect(),
            };
            self.final_pages(p, off, ix, &lists)
        })?;
        Ok(blocks.into_iter().flatten().collect())
    }

    /// The pages of `lists`, in directory order, of the final index block at `off` in piece `p` whose head is `ix`:
    /// their rows read at once, each list's checked by its CRC.
    fn final_pages(
        &self,
        p: &PieceInfo,
        off: u64,
        ix: &IndexBlock<'_>,
        lists: &[TrackList],
    ) -> R<Vec<IndexPage>, S> {
        let bad_head = ReadError::Index(IndexError::BadHead);
        let (Some(first), Some(last)) = (lists.first(), lists.last()) else {
            return Ok(Vec::new());
        };
        // the lists' rows lie back to back in directory order (IndexBlock::read_head)
        let (from, _) = ix.rows_range(first);
        let (last_from, last_n) = ix.rows_range(last);
        let n = last_from
            .checked_add(last_n)
            .and_then(|end| end.checked_sub(from))
            .filter(|n| *n <= MAX_BLOCK_LEN)
            .ok_or(bad_head)?;
        let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
        let mut pages = Vec::new();
        for list in lists {
            let (at, n) = ix.rows_range(list);
            let rows = at
                .checked_sub(from)
                .and_then(|a| bytes.get(a..a.checked_add(n)?))
                .ok_or(ReadError::Index(IndexError::BadHead))?;
            let rows = ix.page_rows(list, rows).map_err(ReadError::Index)?;
            for (k, row) in rows.enumerate() {
                let (from, n, count) = ix
                    .page_range(list, k)
                    .ok_or(ReadError::Index(IndexError::BadHead))?;
                let at = off.saturating_add(wide(from));
                in_piece(p, at, n)?;
                let entry_len = ix.entry_len();
                pages.push(IndexPage {
                    track_id: list.track_id,
                    row,
                    count,
                    place: Place::Final { at, entry_len },
                });
            }
        }
        Ok(pages)
    }

    /// `each` of the final index blocks of piece `p`, given its offset and its head read alone, as the chain goes
    /// back from the close; their results oldest block first. A head that isn't a final index's at its offset is
    /// [IndexError::BadHead].
    pub(super) fn final_heads<T>(
        &self,
        p: &PieceInfo,
        mut each: impl FnMut(u64, &IndexBlock<'_>) -> R<T, S>,
    ) -> R<Vec<T>, S> {
        let mut out = Vec::new();
        let mut at = p.close.as_ref().and_then(|(f, _)| f.final_index);
        while let Some(off) = at {
            let head = self.final_head(p, off)?;
            let ix = IndexBlock::read_head(&head).map_err(ReadError::Index)?;
            if ix.kind() != IndexKind::Final || ix.self_offset() != off {
                return Err(ReadError::Index(IndexError::BadHead));
            }
            out.push(each(off, &ix)?);
            at = ix.prev().filter(|p| *p < off);
        }
        out.reverse();
        Ok(out)
    }

    /// The entries of `page` of piece `i` ([Self::track_pages]), in file order, as [IndexPage::read_entries] reads
    /// them from this reader's bytes.
    pub fn page_entries(&self, i: usize, page: &IndexPage) -> R<Vec<IndexEntry>, S> {
        page.read_entries(&self.src, self.piece(i)?)
    }
}

/// The pages of `entries` a piece holds, [DEFAULT_PAGE_ENTRIES] each: of track `track_id`, or of every track by
/// ascending id for None.
fn held_pages(entries: &[IndexEntry], track_id: Option<TrackId>) -> Vec<IndexPage> {
    let mut held: Vec<IndexEntry> = entries
        .iter()
        .filter(|e| track_id.is_none_or(|id| e.track_id == id))
        .copied()
        .collect();
    // a stable sort: each track's entries keep file order
    held.sort_by_key(|e| e.track_id);
    let per = u32_len(DEFAULT_PAGE_ENTRIES.get()).max(1);
    let mut out = Vec::new();
    for track in held.chunk_by(|a, b| a.track_id == b.track_id) {
        // chunk_by gives no empty run
        let Some(track_id) = track.first().map(|e| e.track_id) else {
            continue;
        };
        let pages = track.chunks(per).zip((0..).step_by(per));
        out.extend(pages.map(|(page, first)| IndexPage {
            track_id,
            row: PageRow::of_held(page),
            count: page.len(),
            place: Place::Held { first },
        }));
    }
    out
}
