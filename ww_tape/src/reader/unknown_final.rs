//! A closed piece whose final index is of a kind this build doesn't know: its blocks from its checkpoints or a scan.

use alloc::vec::Vec;

use super::{ByteSource, Found, PieceInfo, R, TapeReader};
use crate::index::{IndexBlock, IndexEntry};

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
        let mut below = hi;
        while let Some((at, ob, end)) = self.newest_index(hi, start, below)? {
            match IndexBlock::read(&ob.block()) {
                Ok(ix) if at.checked_sub(ix.self_offset()) == Some(start) => {
                    return Ok(entries_of(self.by_checkpoint(hi, start, at, end, &ix)?));
                }
                _ => below = at,
            }
        }
        let found = PieceInfo::new(start, Found::Scan { scanned: 0 });
        Ok(entries_of(self.scan(start, hi, found)?))
    }
}

/// Every entry of `pieces`, in order.
fn entries_of(pieces: Vec<PieceInfo>) -> Vec<IndexEntry> {
    pieces
        .into_iter()
        .flat_map(|p| p.entries.unwrap_or_default())
        .collect()
}
