//! A closed piece whose final index is of a kind this build doesn't know: its blocks from its checkpoints or a scan.

use alloc::vec::Vec;

use super::{After, ByteSource, Found, INDEX_STARTS_MAX, PieceInfo, R, TapeReader};
use crate::Medium;
use crate::index::{IndexBlock, IndexEntry};
use crate::walk::SessionState;

impl<S: ByteSource> TapeReader<S> {
    /// Take the entries of closed piece `p`, whose close starts at `close_at`, from its checkpoints or a scan when
    /// its close names a final index of a kind this build doesn't know ([Close::final_unknown]), which
    /// [PieceInfo::unknown_index] then names. The close says it: nothing more is read for a piece of another final.
    ///
    /// [Close::final_unknown]: crate::piece::Close::final_unknown
    pub(super) fn take_unknown_final(&self, p: &mut PieceInfo, close_at: u64) -> R<(), S> {
        let Some(k) = p.close.as_ref().and_then(|(c, _)| c.final_unknown) else {
            return Ok(());
        };
        p.unknown_index = Some(k);
        p.entries = Some(self.entries_before(p.start, close_at)?);
        Ok(())
    }

    /// The entries of the blocks of the piece at `start` before `hi`: from its newest checkpoint that reads, the
    /// stretch after it scanned, else from a scan of them all.
    fn entries_before(&self, start: u64, hi: u64) -> R<Vec<IndexEntry>, S> {
        Ok(entries_of(self.piece_before(start, hi, After::End)?))
    }

    /// The piece at `start` as its blocks before `hi` give it: from its newest index block before `hi` that reads,
    /// the stretch after that one scanned, else from a scan of them all. `after` says what follows `hi`. At most
    /// [INDEX_STARTS_MAX] good index blocks of other pieces (a tape carried whole in an item) are read on the way;
    /// past them the piece is scanned.
    pub(super) fn piece_before(&self, start: u64, hi: u64, after: After) -> R<Vec<PieceInfo>, S> {
        let mut below = hi;
        let mut foreign = 0;
        while foreign < INDEX_STARTS_MAX
            && let Some((at, ob, end)) = self.newest_index(hi, start, below)?
        {
            match IndexBlock::read(&ob.block()) {
                Ok(ix) if at.checked_sub(ix.self_offset()) == Some(start) => {
                    return self.by_checkpoint(hi, start, at, end, &ix, after);
                }
                _ => below = at,
            }
            foreign = foreign.saturating_add(1);
        }
        let found = PieceInfo::new(start, Found::Scan { scanned: 0 });
        self.scan_with(start, hi, found, SessionState::new(Medium::File), after)
    }
}

/// Every entry of `pieces`, in order.
fn entries_of(pieces: Vec<PieceInfo>) -> Vec<IndexEntry> {
    pieces
        .into_iter()
        .flat_map(|p| p.entries.unwrap_or_default())
        .collect()
}
