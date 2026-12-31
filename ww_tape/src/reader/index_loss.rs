//! A closed piece with a final index block that doesn't read: the blocks it listed found as an unclosed piece's are,
//! from the newest good index block before it and a scan of the stretch after that one.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use super::{
    After, ByteSource, Found, IndexPage, PieceInfo, R, ReadError, TapeReader, first_of, in_piece,
    since, wide,
};
use crate::index::{ENTRY_LEN, IndexBlock, IndexEntry, IndexError, IndexKind, PageRow, TrackList};
use crate::{HEADER_LEN, MAX_BLOCK_LEN};

/// What a reader did without in a closed piece: a final index block that doesn't read, and how the blocks it listed
/// were found ([TapeReader::index_loss]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexLoss {
    /// The newest final index block of the piece that doesn't read: its offset in the piece.
    pub index_at: u64,
    /// Bytes scanned for blocks no index lists: those after the newest good index block before [Self::index_at].
    pub scanned: u64,
    /// Stretches before [Self::index_at] that no index block covers and no scan read, ascending: where each starts
    /// in the byte source and its length, as [PieceInfo::gaps]. A block there may be in no list of the piece.
    pub gaps: Vec<(u64, u64)>,
}

impl IndexLoss {
    /// Whether every block the damaged index listed was found.
    pub fn is_whole(&self) -> bool {
        self.gaps.is_empty()
    }
}

/// The entries of a piece whose final index doesn't read whole, in file order, and what was done without.
#[derive(Clone, Debug)]
pub(super) struct Recovered {
    pub(super) entries: Vec<IndexEntry>,
    pub(super) loss: IndexLoss,
}

/// Whether `e` says bytes of an index block don't read: damage, or an index that contradicts itself.
pub(super) fn is_unread<E>(e: &ReadError<E>) -> bool {
    match e {
        ReadError::Block { .. } => true,
        ReadError::Index(e) => !matches!(
            e,
            IndexError::UnknownKind(_) | IndexError::UnknownIntegrity { .. }
        ),
        _ => false,
    }
}

impl PieceInfo {
    /// The entries held of the piece: those a scan or its checkpoints gave, or those found without a damaged index.
    pub(super) fn held(&self) -> Option<&[IndexEntry]> {
        self.relisted()
            .or(self.entries.as_deref())
            .or_else(|| self.found_again().map(|r| &r.entries[..]))
    }

    /// The stretches of a closed piece found to be missing in its index, as [Self::gaps] gives a scan's.
    pub(super) fn index_gaps(&self) -> &[(u64, u64)] {
        self.found_again().map_or(&[], |r| &r.loss.gaps)
    }

    /// What the lookups so far did without in this closed piece, as [TapeReader::index_loss] gives it.
    pub fn index_loss(&self) -> Option<&IndexLoss> {
        self.found_again().map(|r| &r.loss)
    }

    /// Whether the piece was found by its tail: its final index lists its blocks.
    pub(super) fn is_listed(&self) -> bool {
        self.found == Found::Tail
    }

    /// What was found without a final index block that doesn't read, once a lookup met it.
    fn found_again(&self) -> Option<&Recovered> {
        self.recovered.0.get().and_then(Option::as_ref)
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// What the lookups so far did without in closed piece `i`: a final index block that doesn't read, the blocks it
    /// listed found from the index blocks before it and a scan. None for a piece whose index read wherever a lookup
    /// asked it, and for one whose entries a scan or its checkpoints gave ([PieceInfo::gaps] says what those miss).
    ///
    /// It reads nothing itself: ask it after a lookup. A caller that needs every block of the piece, to copy or count
    /// them, takes [Self::entries] as all of them only where this is None or [whole](IndexLoss::is_whole).
    pub fn index_loss(&self, i: usize) -> R<Option<&IndexLoss>, S> {
        Ok(self.piece(i)?.index_loss())
    }

    /// `held` of the entries held of piece `p`; of a closed piece `read`, which reads its final index, and where that
    /// doesn't read, `held` of the entries found without it.
    pub(super) fn by_index<T>(
        &self,
        p: &PieceInfo,
        held: impl Fn(&[IndexEntry]) -> R<T, S>,
        read: impl FnOnce() -> R<T, S>,
    ) -> R<T, S> {
        self.relist(p)?;
        self.held_or_read(p, held, read)
    }

    /// [Self::by_index] with the entries as the index lists them, those listed under no track too
    /// ([relist](super::relist)).
    pub(super) fn held_or_read<T>(
        &self,
        p: &PieceInfo,
        held: impl Fn(&[IndexEntry]) -> R<T, S>,
        read: impl FnOnce() -> R<T, S>,
    ) -> R<T, S> {
        if let Some(entries) = p.held() {
            return held(entries);
        }
        match read() {
            Err(e) if is_unread(&e) => match self.recovered(p)? {
                Some(r) => held(&r.entries),
                None => Err(e),
            },
            other => other,
        }
    }

    /// The entries of closed piece `p` without its newest final index block that doesn't read, looked for once; None
    /// when each reads whole.
    fn recovered<'p>(&self, p: &'p PieceInfo) -> R<Option<&'p Recovered>, S> {
        if p.recovered.0.get().is_none() {
            let mut found = self.recover_index(p)?;
            if let Some(found) = &mut found {
                self.name_relisted(p, &mut found.entries)?;
            }
            // another lookup may have put the same there meanwhile
            let _held = p.recovered.0.set(found);
        }
        Ok(p.found_again())
    }

    /// Every entry of closed piece `p`: those of its final index blocks down to the newest one that doesn't read, and
    /// before that those of an unclosed piece that ends at it. None when no final index block is damaged.
    fn recover_index(&self, p: &PieceInfo) -> R<Option<Recovered>, S> {
        let mut entries = Vec::new();
        let mut at = p.close.as_ref().and_then(|(fin, _)| fin.final_index);
        // each index block lies before the one naming it
        while let Some(off) = at {
            let Ok(abs) = in_piece::<S::Error>(p, off, HEADER_LEN) else {
                return Ok(None);
            };
            let Ok((b, _)) = self.good_block(abs, p.end)? else {
                let (mut older, loss) = self.before_index(p, off, abs)?;
                self.add_listed(p, off, &mut older)?;
                entries.extend(older);
                entries.sort_by_key(|e| e.offset);
                return Ok(Some(Recovered { entries, loss }));
            };
            // a block whose CRC holds is no damage: what it says wrong its writer wrote
            let block = b.block();
            let Ok(ix) = IndexBlock::read(&block) else {
                return Ok(None);
            };
            if ix.kind() != IndexKind::Final || ix.self_offset() != off {
                return Ok(None);
            }
            entries.extend(ix.entries());
            at = ix.prev().filter(|prev| *prev < off);
        }
        Ok(None)
    }

    /// The entries of the blocks of piece `p` before its damaged index block at `off`, `abs` in the source, and what
    /// was read for them.
    fn before_index(
        &self,
        p: &PieceInfo,
        off: u64,
        abs: u64,
    ) -> R<(Vec<IndexEntry>, IndexLoss), S> {
        let found = self.piece_before(p.start, abs, After::Listed)?;
        let found = first_of(p.start, p.start, found);
        let scanned = match found.found {
            Found::Checkpoint { scanned } | Found::Scan { scanned } => scanned,
            Found::Tail => 0,
        };
        let stopped = found.cut.unwrap_or(found.end);
        let mut gaps = found.gaps;
        if stopped < abs {
            gaps.push((stopped, since(abs, stopped)));
        }
        gaps.sort_unstable();
        let loss = IndexLoss {
            index_at: off,
            scanned,
            gaps,
        };
        Ok((found.entries.unwrap_or_default(), loss))
    }

    /// Add to `entries` those of the lists that still read in the damaged final index block at `off` in piece `p`, of
    /// blocks not among them: the blocks a scan could not reach.
    fn add_listed(&self, p: &PieceInfo, off: u64, entries: &mut Vec<IndexEntry>) -> R<(), S> {
        let head = match self.final_head(p, off) {
            Ok(head) => head,
            Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
            Err(_) => return Ok(()),
        };
        let Ok(ix) = IndexBlock::read_head(&head) else {
            return Ok(());
        };
        if ix.kind() != IndexKind::Final || ix.self_offset() != off {
            return Ok(());
        }
        let known: BTreeSet<u64> = entries.iter().map(|e| e.offset).collect();
        for list in ix.lists() {
            let listed = match self.final_list(p, off, &ix, &list) {
                Ok(listed) => listed,
                Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
                Err(_) => continue,
            };
            entries.extend(listed.into_iter().filter(|e| !known.contains(&e.offset)));
        }
        Ok(())
    }

    /// The entries of `list` in the final index block at `off` of piece `p` whose head is `ix`, read alone.
    fn final_list(
        &self,
        p: &PieceInfo,
        off: u64,
        ix: &IndexBlock<'_>,
        list: &TrackList,
    ) -> R<Vec<IndexEntry>, S> {
        let (from, n) = ix.list_range(list);
        if n > MAX_BLOCK_LEN {
            return Err(ReadError::Index(IndexError::BadEntries));
        }
        let bytes = self.read(in_piece(p, off.saturating_add(wide(from)), n)?, n)?;
        let entries = ix.list_entries(list, &bytes).map_err(ReadError::Index)?;
        Ok(entries.collect())
    }

    /// The entries of `page` of closed piece `p` among those found without a damaged index block. A page of the block's
    /// own lies at its place in its list, taken when every block was found and they fit its row. One of the entries
    /// found so is taken from them. `unread`, why the page doesn't read, else.
    pub(super) fn page_again(
        &self,
        p: &PieceInfo,
        page: &IndexPage,
        unread: ReadError<S::Error>,
    ) -> R<Vec<IndexEntry>, S> {
        if !is_unread(&unread) {
            return Err(unread);
        }
        let found = match self.recovered(p)? {
            Some(_) if page.span().is_none() => return page.read_alone(&self.src, p),
            Some(r) if r.loss.is_whole() => self.page_among(p, page, r)?,
            _ => None,
        };
        found.ok_or(unread)
    }

    /// The entries of `page` among `found`, all of piece `p`: the list's in the damaged index block are its last ones
    /// before that block, as many as its head states. None where they don't fit the page's row, or for a page of
    /// another block.
    fn page_among(
        &self,
        p: &PieceInfo,
        page: &IndexPage,
        found: &Recovered,
    ) -> R<Option<Vec<IndexEntry>>, S> {
        let off = found.loss.index_at;
        let (track_id, key) = page.list();
        let head = match self.final_head(p, off) {
            Ok(head) => head,
            Err(ReadError::Source(e)) => return Err(ReadError::Source(e)),
            Err(_) => return Ok(None),
        };
        let place = || {
            let ix = IndexBlock::read_head(&head).ok()?;
            let list = ix.list(track_id, key)?;
            let (from, len) = ix.list_range(&list);
            let (at, _) = page.span()?;
            let into = usize::try_from(at.checked_sub(off)?)
                .ok()?
                .checked_sub(from)?;
            let first = into.checked_div(ix.entry_len()).filter(|_| into < len)?;
            Some((usize::try_from(list.count).ok()?, first))
        };
        let Some((listed, first)) = place() else {
            return Ok(None);
        };
        let all: Vec<&IndexEntry> = found
            .entries
            .iter()
            .filter(|e| e.offset < off && e.list() == (track_id, key))
            .collect();
        let of_page = all
            .len()
            .checked_sub(listed)
            .and_then(|k| k.checked_add(first))
            .and_then(|k| all.get(k..k.checked_add(page.count)?));
        let Some(of_page) = of_page else {
            return Ok(None);
        };
        let mut bytes = Vec::with_capacity(of_page.len().saturating_mul(ENTRY_LEN));
        for e in of_page {
            bytes.extend_from_slice(&e.encode());
        }
        // a scan gives a chunk no unit hash, so the CRC differs: every other bound of the row holds
        let before = page.row.stated_before(&bytes, ENTRY_LEN);
        let mut row = PageRow::of_entries_after(&bytes, ENTRY_LEN, before);
        row.crc = page.row.crc;
        Ok((row == page.row).then(|| of_page.iter().map(|e| **e).collect()))
    }
}
