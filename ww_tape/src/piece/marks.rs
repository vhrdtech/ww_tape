//! What each piece of a chain proves about ended tracks, for a cut that leaves their rows out of the next head.
//!
//! A row may go only when every piece still in the store proves that it holds nothing a reader needs the row for. A
//! piece proves it in one of two ways:
//!
//! - its own head marks the track ended ([TrackStart::ended]), so the piece holds no data and no state of it and says
//!   itself where its items ended;
//! - neither its head nor its close lists the track, so the piece lies before the track's first record.
//!
//! Anything else is a doubt, and the row stays: a piece of which neither is known, rows of a close that didn't all
//! read, or a head that says records may have been missed ([PieceHead::unlisted_keys_unknown]).

use alloc::collections::{BTreeMap, BTreeSet};

use super::ended::{EndedNumbers, EndedRange};
use super::{PieceHead, TrackStart};
use crate::{OwnerId, TrackId, TrackNum};

/// What the head of one piece says.
#[derive(Clone, Debug, Default)]
struct Marked {
    /// The numbers its rows mark ended
    ended: EndedNumbers,
    /// A track it doesn't list may have records in it all the same
    may_lack_rows: bool,
}

/// The tracks each piece's own head marks ended, by the piece's sequence number ([the module docs](self)).
///
/// The rows a cut leaves in [Closed::tracks](super::Closed::tracks) are those of the next head, with marks the
/// piece's own head lacks: they prove nothing about the piece.
#[derive(Clone, Debug, Default)]
pub(super) struct Marks(BTreeMap<u64, Marked>);

/// A piece in the store, for [Marks::unneeded]: its sequence number, and the rows of its head and its close together.
/// None when they aren't known.
pub(super) type Kept<'r> = (Option<u64>, Option<&'r [TrackStart]>);

impl Marks {
    /// The head of piece `head.ident.seq` has the rows `rows`; `rows_lost` when rows of its close didn't read.
    pub(super) fn note(&mut self, head: &PieceHead, rows: &[TrackStart], rows_lost: bool) {
        self.note_rows(
            head.ident.seq,
            rows,
            rows_lost || head.unlisted_keys_unknown,
        );
    }

    /// [Self::note] of piece `seq`; `may_lack_rows` when a track it doesn't list may have records in it.
    pub(super) fn note_rows(&mut self, seq: u64, rows: &[TrackStart], may_lack_rows: bool) {
        let mut ended = EndedNumbers::new();
        for t in rows.iter().filter(|t| t.ended) {
            ended.add(EndedRange {
                first: t.track_number,
                last: t.track_number,
            });
        }
        let marked = Marked {
            ended,
            may_lack_rows,
        };
        self.0.insert(seq, marked);
    }

    /// How many pieces it holds, some of them gone.
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    /// Forget every piece but those `at_hand`.
    pub(super) fn retain(&mut self, at_hand: &BTreeSet<u64>) {
        self.0.retain(|seq, _| at_hand.contains(seq));
    }

    /// The numbers of the tracks that the head with the rows `current` marks ended and that every piece of `kept`
    /// proves it doesn't need. Give the oldest piece first: it is the likeliest to need a row, and ends the search.
    pub(super) fn unneeded<'r>(
        &self,
        current: &[TrackStart],
        kept: impl IntoIterator<Item = Kept<'r>>,
    ) -> BTreeSet<TrackNum> {
        let mut left: BTreeMap<TrackNum, (TrackId, OwnerId)> = current
            .iter()
            .filter(|t| t.ended)
            .map(|t| (t.track_number, (t.track_id, t.owner)))
            .collect();
        for (seq, rows) in kept {
            if left.is_empty() {
                break;
            }
            let marked = seq.and_then(|seq| self.0.get(&seq));
            let is_marked = |n: &TrackNum| marked.is_some_and(|m| m.ended.contains(*n));
            if left.keys().all(is_marked) {
                continue;
            }
            match (marked, rows) {
                (Some(m), Some(rows)) if !m.may_lack_rows => {
                    let numbers: BTreeSet<TrackNum> = rows.iter().map(|t| t.track_number).collect();
                    let idents: BTreeSet<(TrackId, OwnerId)> =
                        rows.iter().map(|t| (t.track_id, t.owner)).collect();
                    left.retain(|n, ident| {
                        is_marked(n) || !(numbers.contains(n) || idents.contains(ident))
                    });
                }
                // what the piece lists isn't known: only its own marks prove anything
                _ => left.retain(|n, _| is_marked(n)),
            }
        }
        left.into_keys().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::piece::{PieceId, PieceIdent};
    use crate::{Integrity, SessionTag};
    use alloc::vec::Vec;

    fn row(number: u32, ended: bool) -> TrackStart {
        TrackStart {
            track_number: TrackNum::new(number),
            track_id: TrackId::new(u64::from(number) + 100),
            owner: OwnerId([7; 32]),
            next_item: crate::ItemNum::new(5),
            from_tick: 0,
            hash: crate::TrackHash::START,
            incomplete: false,
            not_carried: ended,
            keys_carried: false,
            ended,
        }
    }

    fn head(seq: u64, unlisted: bool) -> PieceHead {
        PieceHead {
            ident: PieceIdent {
                id: PieceId::NONE,
                owner: OwnerId([7; 32]),
                seq,
            },
            prev: None,
            prev_session: SessionTag::NONE,
            integrity: Integrity::Full,
            unlisted_keys_unknown: unlisted,
        }
    }

    fn numbers(found: &BTreeSet<TrackNum>) -> Vec<u32> {
        found.iter().map(|n| n.get()).collect()
    }

    /// A row goes only with a proof from every piece; each kind of doubt keeps it.
    #[test]
    fn any_doubt_keeps_the_row() {
        let current = [row(1, true), row(2, true), row(3, false)];
        let live = [row(1, false), row(3, false)];
        let before = [row(3, false)];
        let mut marks = Marks::default();
        marks.note(&head(0, false), &before, false);
        marks.note(&head(1, false), &live, false);
        marks.note(&head(2, false), &current, false);
        marks.note(&head(3, true), &before, false);
        marks.note(&head(4, false), &before, true);
        let of = |kept: &[Kept<'_>]| numbers(&marks.unneeded(&current, kept.iter().copied()));
        assert_eq!(of(&[]), [1, 2], "no piece kept");
        assert_eq!(of(&[(Some(0), Some(&before))]), [1, 2], "before its data");
        assert_eq!(of(&[(Some(2), None)]), [1, 2], "marked by its own head");
        assert_eq!(of(&[(Some(1), Some(&live))]), [2], "a piece with its data");
        let all: [Kept<'_>; 3] = [
            (Some(0), Some(&before)),
            (Some(1), Some(&live)),
            (Some(2), Some(&current)),
        ];
        assert_eq!(of(&all), [2], "one of three needs it");
        // the rows a cut left behind carry the next head's marks: no proof
        assert_eq!(
            of(&[(Some(1), Some(&current))]),
            [0u32; 0],
            "the next head's marks"
        );
        for (doubt, kept) in [
            ("rows not known", (Some(0), None)),
            ("no sequence number", (None, Some(&before[..]))),
            ("a head never read", (Some(9), Some(&before[..]))),
            ("records may be unlisted", (Some(3), Some(&before[..]))),
            ("rows of the close lost", (Some(4), Some(&before[..]))),
        ] {
            assert_eq!(of(&[kept]), [0u32; 0], "{doubt}");
        }
    }

    /// An identity under another number is a need too.
    #[test]
    fn the_same_track_under_another_number_keeps_the_row() {
        let current = [row(1, true)];
        let other = [TrackStart {
            track_number: TrackNum::new(8),
            ..row(1, false)
        }];
        let mut marks = Marks::default();
        marks.note(&head(0, false), &other, false);
        let found = marks.unneeded(&current, [(Some(0), Some(&other[..]))]);
        assert_eq!(numbers(&found), [0u32; 0]);
    }
}
