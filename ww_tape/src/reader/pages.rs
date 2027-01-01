//! Pages of a track's index entries, list by list: the rows of a piece's final index, read without an entry, and a
//! page's entries read alone; see [PageRow] and [ListKey].

use alloc::vec::Vec;

use super::index_loss::is_unread;
use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, in_order, in_piece, wide};
use crate::chunk::u32_len;
use crate::index::{
    DEFAULT_PAGE_ENTRIES, IndexBlock, IndexEntry, IndexError, ListKey, PageRow, PutKey,
    STATE_TRACK_ID, TrackList, is_structural,
};
use crate::{BlockError, MAX_BLOCK_LEN, TrackId, TrackNum};

/// A page of one list of a track's index entries in a piece: what its row says of them, and where they are.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IndexPage {
    /// The track whose entries the page holds.
    pub track_id: TrackId,
    /// The list of the track the page is of: the block kind, summary tree and level of its entries.
    pub key: ListKey,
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
    /// Among the entries the reader holds for the piece: the list's entry the page starts at.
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
    /// piece. A page of another piece, track or list is refused. The range relation is checked over a whole track by
    /// [TapeReader::track_entries], not within a page; [in_file_order](crate::index::in_file_order) checks the
    /// entries of several pages merged.
    ///
    /// A page that doesn't read, of a final index or of the entries found without a damaged one, is looked for among
    /// the entries found without that index, where all of them were found and they fit its row. They are found once
    /// and kept in `piece` ([PieceInfo::index_loss]).
    pub fn read_entries<S: ByteSource + ?Sized>(
        &self,
        src: &S,
        piece: &PieceInfo,
    ) -> Result<Vec<IndexEntry>, ReadError<S::Error>> {
        match self.read_alone(src, piece) {
            Err(e) if is_unread(&e) && piece.is_listed() => {
                TapeReader::over(src)?.page_again(piece, self, e)
            }
            other => other,
        }
    }

    /// [Self::read_entries] of the page's own bytes, or of the entries the piece holds.
    pub(super) fn read_alone<S: ByteSource + ?Sized>(
        &self,
        src: &S,
        piece: &PieceInfo,
    ) -> Result<Vec<IndexEntry>, ReadError<S::Error>> {
        piece.of_this_version()?;
        piece.readable(piece.head_with(|at, n| read_at(src, at, n))?)?;
        let bad = ReadError::Index(IndexError::BadEntries);
        let entries = match (self.place, piece.held()) {
            (Place::Final { at, entry_len }, _) => {
                let n = self.count.checked_mul(entry_len).ok_or(bad)?;
                // a page's entries lie in its index block
                if n > MAX_BLOCK_LEN {
                    return Err(ReadError::Index(IndexError::BadEntries));
                }
                let bytes = read_at(src, in_piece(piece, at, n)?, n)?;
                crate::index::page_entries(self.row, entry_len, &bytes, self.list())
                    .map_err(ReadError::Index)?
                    .collect()
            }
            (Place::Held { first }, Some(e)) => {
                let list = e.iter().filter(|e| e.list() == self.list());
                // the put before the page's first, the last of the page before
                let before = first
                    .checked_sub(1)
                    .and_then(|k| list.clone().nth(k))
                    .and_then(PutKey::of);
                let held: Vec<_> = list.skip(first).take(self.count).copied().collect();
                if held.len() != self.count || PageRow::of_held(&held, before) != self.row {
                    return Err(bad);
                }
                held
            }
            _ => return Err(bad),
        };
        if entries.iter().any(|e| e.list() != self.list()) {
            return Err(ReadError::Index(IndexError::BadEntries));
        }
        in_order(piece, entries)
    }

    /// The page's list: its track and key.
    pub fn list(&self) -> (TrackId, ListKey) {
        (self.track_id, self.key)
    }
}

/// Which lists a reader reads.
#[derive(Copy, Clone, Debug)]
pub(super) enum Lists {
    /// Every list of the piece.
    All,
    /// Every list of one track.
    Track(TrackId),
    /// One list of one track.
    One(TrackId, ListKey),
    /// The lists of the state records ([STATE_TRACK_ID]) of one state track, 0: the definitions
    /// ([ListKey::state_track]).
    State(u32),
}

impl Lists {
    /// Whether the lists hold entry `e`.
    pub(super) fn hold(self, e: &IndexEntry) -> bool {
        match self {
            Self::All => true,
            Self::Track(id) => e.track_id == id,
            Self::One(id, key) => e.list() == (id, key),
            Self::State(n) => e.track_id == STATE_TRACK_ID && ListKey::of(e).is_state_track(n),
        }
    }

    /// The lists of final index head `ix` these are, in directory order: back to back.
    pub(super) fn of(self, ix: &IndexBlock<'_>) -> Vec<TrackList> {
        match self {
            Self::All => ix.lists().collect(),
            Self::Track(id) => ix.track_lists(id).collect(),
            Self::One(id, key) => ix.list(id, key).into_iter().collect(),
            Self::State(n) => ix.state_lists(n).collect(),
        }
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
    /// The pages of every list of track `track_id` in piece `i` ([ListKey]): those of each final index block, its
    /// oldest block first and each block's lists by ascending key, or of [DEFAULT_PAGE_ENTRIES] entries each for a
    /// piece whose entries a scan or its checkpoints gave.
    ///
    /// A closed piece reads only the heads of its final index blocks and the track's page rows in each. A range
    /// lookup keeps the pages whose rows hold it ([PageRow::holds_items], [PageRow::reaches_ticks]) and reads them
    /// with [Self::page_entries]: entries keep file order, so the rows, not the order, say where an item is.
    pub fn track_pages(&self, i: usize, track_id: TrackId) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Lists::Track(track_id))
    }

    /// The pages of one list of track `track_id` in piece `i`, the entries of one block kind, summary tree and level
    /// (`key`), as [Self::track_pages] gives them: one level of a summary tree reads its own page rows and no other.
    pub fn list_pages(&self, i: usize, track_id: TrackId, key: ListKey) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Lists::One(track_id, key))
    }

    /// The pages of every list in piece `i`, as [Self::track_pages] gives each track's: of a final index, its oldest
    /// block first and each block's lists by ascending track id, then key; else by ascending track id, then key.
    ///
    /// A closed piece reads each final index block's head and its page rows, once each, and no entry: a page row
    /// that fails its list's CRC fails the call.
    pub fn piece_pages(&self, i: usize) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Lists::All)
    }

    /// The pages of the definitions in piece `i`, the state records of track 0 ([ListKey::state_track] 0), as
    /// [Self::track_pages] gives them: what an open reads, and no page of puts.
    pub fn definition_pages(&self, i: usize) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Lists::State(0))
    }

    /// The pages of the puts to state track `track` in piece `i` ([ListKey::state_track]), as [Self::track_pages]
    /// gives them. Each row states the smallest and largest tick of its puts: a lookup by tick keeps the pages whose
    /// rows reach it ([PageRow::reaches_ticks]).
    pub fn state_pages(&self, i: usize, track: TrackNum) -> R<Vec<IndexPage>, S> {
        self.pages_of(i, Lists::State(track.get()))
    }

    /// Up to `max` entries of data blocks at the end of piece `i`'s index, newest first, each block once; structural
    /// blocks ([is_structural]) are left out. They are a closed piece's newest blocks only of the tracks whose lists
    /// end its newest final index block.
    ///
    /// The cost doesn't grow with the piece: besides the heads of the final index blocks, which the reader keeps, it is
    /// one read of `max` entries, and one more for each newer index block that lists no data. The entries of a final
    /// index are not checked against their list's CRC, which is over the whole list: the block itself says whether it
    /// is good.
    pub fn last_data_entries(&self, i: usize, max: usize) -> R<Vec<IndexEntry>, S> {
        let p = self.piece(i)?;
        self.held_or_read(
            p,
            |held| Ok(newest_data(held.iter().rev().copied(), max)),
            || {
                for (off, head) in self.final_chain(p)?.iter() {
                    let ix = IndexBlock::read_head(head).map_err(ReadError::Index)?;
                    let mut found = self.end_of_lists(p, *off, &ix, max)?;
                    found.sort_by_key(|e| core::cmp::Reverse(e.offset));
                    let found = newest_data(found.into_iter(), max);
                    if !found.is_empty() {
                        return Ok(found);
                    }
                }
                Ok(Vec::new())
            },
        )
    }

    /// The last `max` entries up to the end of the last list of data of the final index block at `off` in piece `p`
    /// whose head is `ix`, read at once: a list of a track's own, or one of state records where there is no other.
    fn end_of_lists(
        &self,
        p: &PieceInfo,
        off: u64,
        ix: &IndexBlock<'_>,
        max: usize,
    ) -> R<Vec<IndexEntry>, S> {
        let of_data = |t: &TrackList| !is_structural(t.key.kind);
        let own = ix.lists().filter(|t| t.track_id != STATE_TRACK_ID);
        let last = own.filter(of_data).last();
        let Some(list) = last.or_else(|| ix.lists().filter(of_data).last()) else {
            return Ok(Vec::new());
        };
        let bad = || ReadError::Index(IndexError::BadEntries);
        let end = u32_len(list.first).saturating_add(u32_len(list.count));
        let from = ix.entry_offset(end.saturating_sub(max)).ok_or_else(bad)?;
        let to = ix.entry_offset(end).ok_or_else(bad)?;
        // the entries lie in the index block
        let n = to
            .checked_sub(from)
            .filter(|n| *n <= MAX_BLOCK_LEN)
            .ok_or_else(bad)?;
        let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
        let entries = bytes.chunks_exact(ix.entry_len());
        let entries = entries.filter_map(|b| b.first_chunk().map(IndexEntry::decode));
        // an entry is unchecked: only a block that lies before the index is read
        let lies = |e: &IndexEntry| {
            let end = e.offset.checked_add(u64::from(e.len));
            end.is_some_and(|end| end <= off)
        };
        Ok(entries.filter(lies).collect())
    }

    /// The pages of `lists` in piece `i`.
    fn pages_of(&self, i: usize, which: Lists) -> R<Vec<IndexPage>, S> {
        let p = self.piece(i)?;
        self.by_index(
            p,
            |held| Ok(held_pages(held, which)),
            || {
                let blocks =
                    self.final_heads(p, |off, ix| self.final_pages(p, off, ix, &which.of(ix)))?;
                Ok(blocks.into_iter().flatten().collect())
            },
        )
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
                    key: list.key,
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
    /// [IndexError::BadHead]. The heads once read are kept (up to `FINAL_HEAD_BYTES_KEPT_MAX`).
    pub(super) fn final_heads<T>(
        &self,
        p: &PieceInfo,
        mut each: impl FnMut(u64, &IndexBlock<'_>) -> R<T, S>,
    ) -> R<Vec<T>, S> {
        let mut out = Vec::new();
        for (off, head) in self.final_chain(p)?.iter() {
            let ix = IndexBlock::read_head(head).map_err(ReadError::Index)?;
            out.push(each(*off, &ix)?);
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

/// The first `max` of `entries`, newest first, that name a block of data, each block once.
fn newest_data(entries: impl Iterator<Item = IndexEntry>, max: usize) -> Vec<IndexEntry> {
    let mut out: Vec<IndexEntry> = Vec::new();
    // a longer block is damage
    let of_data = |e: &IndexEntry| !is_structural(e.kind) && u32_len(e.len) <= MAX_BLOCK_LEN;
    for e in entries.filter(of_data) {
        if out.len() >= max {
            break;
        }
        // a block of state records has an entry for each
        if out.last().is_none_or(|l| l.offset != e.offset) {
            out.push(e);
        }
    }
    out
}

/// The pages of `entries` a piece holds, [DEFAULT_PAGE_ENTRIES] each, of the lists `which` names, by ascending
/// track id, then key. A list's first page takes its first put as a copy of nothing ([PagePuts](crate::PagePuts)):
/// the reader doesn't know the pieces before.
fn held_pages(entries: &[IndexEntry], which: Lists) -> Vec<IndexPage> {
    let mut held: Vec<IndexEntry> = entries.iter().filter(|e| which.hold(e)).copied().collect();
    // a stable sort: each list's entries keep file order
    held.sort_by_key(IndexEntry::list);
    let per = u32_len(DEFAULT_PAGE_ENTRIES.get()).max(1);
    let mut out = Vec::new();
    for list in held.chunk_by(|a, b| a.list() == b.list()) {
        // chunk_by gives no empty run
        let Some((track_id, key)) = list.first().map(IndexEntry::list) else {
            continue;
        };
        let pages = list.chunks(per).zip((0usize..).step_by(per));
        out.extend(pages.map(|(page, first)| {
            let before = first
                .checked_sub(1)
                .and_then(|k| list.get(k))
                .and_then(PutKey::of);
            IndexPage {
                track_id,
                key,
                row: PageRow::of_held(page, before),
                count: page.len(),
                place: Place::Held { first },
            }
        }));
    }
    out
}
