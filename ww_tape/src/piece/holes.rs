//! The holes the closes at hand name ([RemovedHole]), taken together: which pieces are named, and whether a piece still
//! at hand inside a hole is one of the pieces removed.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::{ContentHash, PieceId, RemovedHole};

/// What the rows say of one piece: a hole's row names its first piece by id, its last by id and hash.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Fact {
    id: PieceId,
    hash: Option<ContentHash>,
    /// Two rows name the piece with another id or hash
    disputed: bool,
}

/// The rows of removed pieces of the closes at hand, joined where they touch or overlap.
///
/// Its size is that of the rows, however many pieces a row names.
#[derive(Debug, Default)]
pub(crate) struct Holes {
    /// The sequence numbers named, as first and last: ascending, neither touching nor overlapping
    spans: Vec<(u64, u64)>,
    facts: BTreeMap<u64, Fact>,
    /// The rows, by first piece, the longer first
    rows: Vec<RemovedHole>,
}

/// A piece at hand, as far as [Holes::place] needs it: its number, id and hash, and what it names on either side.
#[derive(Copy, Clone, Debug)]
pub(crate) struct AtHand {
    pub(crate) seq: u64,
    pub(crate) id: PieceId,
    /// The previous piece's hash and id, from the head
    pub(crate) prev: Option<(ContentHash, PieceId)>,
    /// The content hash and next id of the last close, a cut; None for a piece that doesn't end there
    pub(crate) end: Option<(ContentHash, PieceId)>,
}

/// What a piece at hand is to the holes named.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// No row names it, or the rows name another piece by its number and it links to the piece after it: a piece of
    /// the chain.
    Kept,
    /// One of the pieces removed, its delete not done yet: a row names it by id and hash, or its links lead to such a
    /// piece.
    Left,
    /// Inside a hole, and nothing shows that it is the piece removed.
    Unproven,
}

impl Holes {
    /// The holes `rows` name.
    pub(crate) fn of<'r>(rows: impl Iterator<Item = &'r RemovedHole>) -> Self {
        let mut rows: Vec<RemovedHole> = rows.copied().collect();
        rows.sort_by_key(|h| (h.first, core::cmp::Reverse(h.last)));
        rows.dedup();
        let mut spans: Vec<(u64, u64)> = Vec::new();
        let mut facts: BTreeMap<u64, Fact> = BTreeMap::new();
        let mut take = |seq, id, hash: Option<ContentHash>| {
            facts
                .entry(seq)
                .and_modify(|f: &mut Fact| {
                    f.disputed |= f.id != id || f.hash.zip(hash).is_some_and(|(a, b)| a != b);
                    f.hash = f.hash.or(hash);
                })
                .or_insert(Fact {
                    id,
                    hash,
                    disputed: false,
                });
        };
        for h in &rows {
            take(h.first, h.first_id, None);
            take(h.last, h.last_id, Some(h.last_hash));
            match spans.last_mut() {
                Some((_, last)) if h.first <= last.saturating_add(1) => *last = h.last.max(*last),
                _ => spans.push((h.first, h.last)),
            }
        }
        Self { spans, facts, rows }
    }

    /// Whether a row names the piece `seq`.
    pub(crate) fn holds(&self, seq: u64) -> bool {
        self.covers(seq, seq)
    }

    /// Whether the rows name every piece of `first..=last`.
    fn covers(&self, first: u64, last: u64) -> bool {
        let after = self.spans.partition_point(|(from, _)| *from <= first);
        after
            .checked_sub(1)
            .and_then(|i| self.spans.get(i))
            .is_some_and(|(_, to)| last <= *to)
    }

    /// What the rows say of the ends of the missing pieces `first..=last`: the first one's id, the last one's hash and
    /// id, each None where the piece lies inside a hole. None when a piece of them is not named, or named by two rows
    /// with another id or hash.
    pub(crate) fn ends(&self, first: u64, last: u64) -> Option<HoleEnds> {
        if first > last
            || !self.covers(first, last)
            || self.facts.range(first..=last).any(|(_, f)| f.disputed)
        {
            return None;
        }
        Some(HoleEnds {
            first: self.facts.get(&first).map(|f| f.id),
            last: self
                .facts
                .get(&last)
                .and_then(|f| f.hash.map(|hash| (hash, f.id))),
        })
    }

    /// What each of `pieces` is to the holes; they are ascending by distinct sequence numbers.
    ///
    /// A hole's row names only its ends, so a piece inside it is known by its links alone: they lead over the pieces
    /// after it, each at hand, to one a row names by id and hash. Removal deletes a hole's pieces oldest first, so
    /// the pieces a crash leaves are its last ones and link up.
    pub(crate) fn place(&self, pieces: &[AtHand]) -> Vec<Place> {
        let mut places = Vec::with_capacity(pieces.len());
        let mut after: Option<(&AtHand, Place)> = None;
        for p in pieces.iter().rev() {
            let place = if self.holds(p.seq) {
                let fact = self.facts.get(&p.seq).filter(|f| !f.disputed);
                let named = p.end.is_some_and(|(hash, _)| {
                    fact.is_some_and(|f| f.id == p.id && f.hash == Some(hash))
                });
                let linked = after.filter(|(next, _)| {
                    p.seq.checked_add(1) == Some(next.seq)
                        && p.end.is_some_and(|(hash, id)| {
                            id == next.id && next.prev == Some((hash, p.id))
                        })
                });
                match linked {
                    _ if named => Place::Left,
                    // a piece the chain goes on from is there: what is there wins over a row that names another
                    Some((_, place)) => place,
                    None => Place::Unproven,
                }
            } else {
                Place::Kept
            };
            places.push(place);
            after = Some((p, place));
        }
        places.reverse();
        places
    }

    /// The rows to name again for the holes to stay named: each once, none that lies inside another, none a piece of
    /// which is disputed, none whose pieces are all at hand, as `at_hand` counts them in a range.
    pub(crate) fn to_name(&self, at_hand: impl Fn(u64, u64) -> u64) -> Vec<RemovedHole> {
        let mut out: Vec<RemovedHole> = Vec::new();
        for h in &self.rows {
            let disputed = [h.first, h.last]
                .iter()
                .any(|seq| self.facts.get(seq).is_some_and(|f| f.disputed));
            if disputed || out.last().is_some_and(|o| o.covers(h)) {
                continue;
            }
            if at_hand(h.first, h.last) < h.pieces() {
                out.push(*h);
            }
        }
        out
    }
}

/// What the rows say of the ends of a hole ([Holes::ends]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct HoleEnds {
    /// The id of the first missing piece; None when it lies inside a hole whose first pieces are at hand
    pub(crate) first: Option<PieceId>,
    /// The hash and id of the last missing piece; None when it lies inside a hole whose last pieces are at hand
    pub(crate) last: Option<(ContentHash, PieceId)>,
}

impl HoleEnds {
    /// Whether the piece before the hole, which names `next`, links to it: `left` when that piece is one of the
    /// removed ones itself, whose successor no row need name.
    pub(crate) fn follows(&self, next: Option<PieceId>, left: bool) -> bool {
        next.is_some_and(|next| self.first.map_or(left, |id| id == next))
    }

    /// Whether the piece after the hole, whose head names `prev`, links to it; `left` as in [Self::follows].
    pub(crate) fn leads_to(&self, prev: Option<(ContentHash, PieceId)>, left: bool) -> bool {
        prev.is_some_and(|prev| self.last.map_or(left, |last| last == prev))
    }
}

/// The holes of a chain being written, ascending, no piece in two; two may touch.
///
/// Touching holes are joined only once no piece of either is at hand ([Self::settle]): until then each keeps the hash
/// of its last piece, by which a resume knows the pieces a crash left of it ([Holes::place]).
#[derive(Clone, Debug, Default)]
pub(crate) struct ChainHoles(Vec<RemovedHole>);

impl ChainHoles {
    /// The holes the closes at hand name past piece `lowest`, the lowest that stays. Rows that overlap are one hole; a
    /// row lying inside another is part of it.
    pub(crate) fn read(holes: &Holes, lowest: u64) -> Self {
        let mut out: Vec<RemovedHole> = Vec::new();
        for h in holes.to_name(|_, _| 0) {
            if h.first <= lowest {
                continue;
            }
            match out.last_mut() {
                Some(o) if h.first <= o.last => {
                    if let Some(joined) = o.joined(&h) {
                        *o = joined;
                    }
                }
                _ => out.push(h),
            }
        }
        Self(out)
    }

    pub(crate) fn all(&self) -> &[RemovedHole] {
        &self.0
    }

    /// The hole that holds piece `seq`.
    pub(crate) fn holding(&self, seq: u64) -> Option<&RemovedHole> {
        let after = self.0.partition_point(|h| h.first <= seq);
        self.0.get(after.checked_sub(1)?).filter(|h| h.holds(seq))
    }

    /// Drop the holes before piece `lowest`, the lowest that stays: the chain reads as cut there. Then join the holes
    /// that touch and hold no piece of `at_hand`, ascending: pieces removed whose tapes may still be there.
    pub(crate) fn settle(&mut self, lowest: u64, at_hand: &[u64]) {
        let settled = |h: &RemovedHole| {
            let from = at_hand.partition_point(|seq| *seq < h.first);
            at_hand.get(from).is_none_or(|seq| *seq > h.last)
        };
        let mut out: Vec<RemovedHole> = Vec::with_capacity(self.0.len());
        for h in self.0.drain(..).filter(|h| h.first > lowest) {
            match out.last_mut() {
                Some(o) if settled(o) && settled(&h) => match o.joined(&h) {
                    Some(joined) => *o = joined,
                    None => out.push(h),
                },
                _ => out.push(h),
            }
        }
        self.0 = out;
    }

    /// How many holes there are with `new` added, those that touch counted as one: what is left once their pieces are
    /// deleted.
    pub(crate) fn count_with(&self, new: &[RemovedHole]) -> usize {
        let mut spans: Vec<(u64, u64)> = self
            .0
            .iter()
            .chain(new)
            .map(|h| (h.first, h.last))
            .collect();
        spans.sort_unstable();
        let joins = spans
            .iter()
            .zip(spans.iter().skip(1))
            .filter(|(a, b)| a.1.checked_add(1) == Some(b.0))
            .count();
        spans.len().saturating_sub(joins)
    }

    /// Add the holes `new`, of pieces no hole holds.
    pub(crate) fn add(&mut self, new: &[RemovedHole]) {
        self.0.extend_from_slice(new);
        self.0.sort_by_key(|h| h.first);
    }
}
