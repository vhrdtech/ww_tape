//! [Pieces]: the exact ranges of a file that are here beside its blocks.

use core::ops::Range;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Where a piece's bytes are.
#[derive(Clone, Debug)]
pub(crate) enum Held {
    /// In memory alone.
    Memory(Arc<Vec<u8>>),
    /// In the cache, by its record. `checked` says that they matched its hash since the file was opened and not cut.
    Disk { record: u64, checked: bool },
}

/// A range whose bytes are here.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub(crate) range: Range<u64>,
    pub(crate) held: Held,
}

/// The pieces of a file, by their start. None holds another, so their ends ascend as their starts do.
#[derive(Debug, Default)]
pub(crate) struct Pieces(BTreeMap<u64, Piece>);

impl Pieces {
    /// Take in `piece`, in place of those it holds; false when one that is here holds it.
    pub(crate) fn insert(&mut self, piece: Piece) -> bool {
        let range = piece.range.clone();
        if range.start >= range.end {
            return false;
        }
        let holds = |p: &Piece| p.range.end >= range.end;
        if self.at(range.start).is_some_and(holds) {
            return false;
        }
        // only those that start inside may lie in it whole
        let within: Vec<u64> = self
            .0
            .range(range.start..range.end)
            .take_while(|(_, p)| p.range.end <= range.end)
            .map(|(start, _)| *start)
            .collect();
        for start in within {
            self.0.remove(&start);
        }
        self.0.insert(range.start, piece);
        true
    }

    /// The piece with the byte `at` that reaches furthest.
    pub(crate) fn at(&self, at: u64) -> Option<&Piece> {
        let (_, piece) = self.0.range(..=at).next_back()?;
        (piece.range.end > at).then_some(piece)
    }

    /// The parts of `range` that no piece holds, in order.
    pub(crate) fn gaps(&self, range: Range<u64>) -> Vec<Range<u64>> {
        let mut gaps = Vec::new();
        let mut at = range.start;
        while at < range.end {
            if let Some(piece) = self.at(at) {
                at = piece.range.end;
                continue;
            }
            let next = self.0.range(at..range.end).next();
            let end = next.map_or(range.end, |(start, _)| *start);
            gaps.push(at..end);
            at = end;
        }
        gaps
    }

    /// Let go of the piece that is `range`, when it is held as `is` says.
    pub(crate) fn remove(&mut self, range: &Range<u64>, is: impl FnOnce(&Held) -> bool) {
        if self
            .0
            .get(&range.start)
            .is_some_and(|p| p.range == *range && is(&p.held))
        {
            self.0.remove(&range.start);
        }
    }

    /// The piece on disk that is `range` matched its hash.
    pub(crate) fn set_checked(&mut self, range: &Range<u64>) {
        if let Some(piece) = self.0.get_mut(&range.start)
            && piece.range == *range
            && let Held::Disk { checked, .. } = &mut piece.held
        {
            *checked = true;
        }
    }

    /// No piece on disk counts as checked any more.
    pub(crate) fn uncheck(&mut self) {
        for piece in self.0.values_mut() {
            if let Held::Disk { checked, .. } = &mut piece.held {
                *checked = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::narrow;

    fn piece(range: Range<u64>) -> Piece {
        let bytes = vec![0; narrow(range.end - range.start)];
        Piece {
            range,
            held: Held::Memory(Arc::new(bytes)),
        }
    }

    /// Against a set of bytes, over ranges of a small file.
    #[test]
    fn gaps_are_the_bytes_no_piece_holds() {
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = |below: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % below
        };
        for _ in 0..300 {
            let mut pieces = Pieces::default();
            let mut here = [false; 64];
            for _ in 0..12 {
                let start = random(64);
                let range = start..(start + random(20)).min(64);
                pieces.insert(piece(range.clone()));
                range.for_each(|b| here[narrow(b)] = true);
                let asked = random(32)..32 + random(32);
                let gaps = pieces.gaps(asked.clone());
                assert!(gaps.windows(2).all(|g| g[0].end < g[1].start), "{gaps:?}");
                for b in asked {
                    let lacks = gaps.iter().any(|g| g.contains(&b));
                    assert_eq!(lacks, !here[narrow(b)], "byte {b} of {pieces:?}");
                }
            }
        }
    }

    #[test]
    fn a_piece_takes_the_place_of_those_in_it() {
        let mut pieces = Pieces::default();
        assert!(pieces.insert(piece(10..20)));
        assert!(!pieces.insert(piece(12..20)), "held already");
        assert!(!pieces.insert(piece(5..5)), "empty");
        assert!(pieces.insert(piece(15..30)), "reaches further");
        assert!(pieces.insert(piece(5..30)));
        assert_eq!(pieces.0.len(), 1);
        pieces.remove(&(5..29), |_| true);
        assert!(pieces.at(29).is_some(), "another range");
        pieces.remove(&(5..30), |_| true);
        assert!(pieces.at(29).is_none());
    }
}
