//! [check_chain]: how the pieces at hand of one recording link up.

use alloc::vec::Vec;

use super::holes::{AtHand, Holes, Place};
use super::{CloseReason, ContentHash, Integrity, PieceId, PieceIdent, RemovedHole};
use crate::index::IndexError;

/// What a reader knows of one piece: its head and, when it was closed, its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceSummary {
    pub ident: PieceIdent,
    /// The previous piece's content hash and id, from the head; None for the first piece.
    pub prev: Option<(ContentHash, PieceId)>,
    /// Reason, content hash and next id from the last close record or tail; None for a piece never closed.
    pub end: Option<(CloseReason, ContentHash, Option<PieceId>)>,
    /// The piece has bytes after its last close record and tail, or its last close has no whole tail: written on
    /// after that close, the writer still writing or stopped by a crash.
    pub unclosed: bool,
    /// How the head read.
    pub head: HeadStatus,
    /// The holes of the chain its close in force names, of pieces removed on purpose, ascending by sequence number.
    pub removed: Vec<RemovedHole>,
    /// The piece's level, from its head; None when the head didn't read. Below [Integrity::Full] its content hash is
    /// absent: a link from it is by id and sequence number only ([ChainLink::Unproven]).
    pub integrity: Option<Integrity>,
}

/// How a piece's head read, for [PieceSummary::head].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HeadStatus {
    /// Read whole: ident and previous piece from it.
    Read,
    /// Lost (damaged): ident from the close, previous piece unknown (None).
    Lost,
    /// A head of an integrity level this build doesn't know (the error, [IndexError::UnknownIntegrity]): ident and
    /// previous piece from it, the piece's contents unread.
    Refused(IndexError),
}

/// How two pieces next to each other by sequence number relate.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ChainLink {
    /// The later head names the earlier piece by hash and id, and the earlier piece's last close, a cut, names the
    /// later id.
    Linked,
    /// As [Self::Linked] by id, but the earlier piece is below [Integrity::Full]: it has no content hash, so the link
    /// is not proven by hash.
    Unproven,
    /// Pieces between them are missing.
    Gap { missing: u64 },
    /// Adjacent sequence numbers, but the hashes or ids don't match, or the earlier piece's last close is no cut: not
    /// the same chain, or a piece was rewritten.
    Broken,
    /// The earlier piece doesn't end at a close record: it was cut off, or written on after its close, and the chain
    /// went on regardless.
    Unclosed,
    /// The earlier piece's end names the later one's id, but the later piece's head is lost ([HeadStatus::Lost]):
    /// linked one way only.
    HeadLost,
    /// The `pieces` between them were removed on purpose: closes at hand name each of them ([RemovedHole]), the
    /// earlier piece's last close, a cut, names the first one's id, and the later head names the last one's hash and
    /// id.
    Removed { pieces: u64 },
}

/// How the chain ends.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ChainEnd {
    /// The last piece ends at a close record, for the reason it says.
    Closed { reason: CloseReason },
    /// The last piece says the recording goes on in a piece that isn't here.
    TailCut,
    /// The last piece has bytes after its last close record, or none: being written, or cut off by a crash.
    Unclosed,
}

/// [check_chain]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainReport {
    /// Indices into the pieces given, by sequence number.
    pub order: Vec<usize>,
    /// The first piece at hand has a previous piece: the chain's start was deleted (retention), not damaged. False when
    /// the pieces before it were removed on purpose ([Self::head_removed]).
    pub head_cut: bool,
    /// Pieces before the first at hand removed on purpose: a close at hand names each of them from sequence number 0
    /// on ([RemovedHole]), and the first head at hand names the last one's hash and id. 0 for none.
    pub head_removed: u64,
    /// `links[i]` is between `order[i]` and `order[i + 1]`.
    pub links: Vec<ChainLink>,
    pub end: ChainEnd,
    /// Two pieces with one sequence number or of another owner than the first: left out of `order`.
    pub strays: Vec<usize>,
    /// Pieces whose head is of an integrity level this build doesn't know ([HeadStatus::Refused]): linked as their
    /// heads say, their contents unread.
    pub refused: Vec<usize>,
    /// Pieces at hand inside a hole ([Self::removed]) that nothing shows to be the pieces removed: no row names them by
    /// id and hash, and their links lead to no piece one names. A copy put back alone is one. They are left out of
    /// `order` and are no damage: the chain reads as if they were gone.
    pub unproven: Vec<usize>,
    /// The holes the closes at hand name, ascending by sequence number, none inside another.
    ///
    /// A hole whose first or last piece another close names with another id or hash is left out, and links over it read
    /// as a gap. A hole whose pieces are all still at hand is left out too: a row plays no part in a link between
    /// pieces that are there. A writer naming more removed pieces in a later piece gives these again
    /// ([TapeWriter::record_holes](crate::TapeWriter::record_holes)), so they outlive the piece naming them.
    pub removed: Vec<RemovedHole>,
}

impl ChainReport {
    /// [Self::is_whole], each link proven by hash: no piece but the last below [Integrity::Full].
    pub fn is_proven(&self) -> bool {
        self.is_whole() && !self.links.contains(&ChainLink::Unproven)
    }

    /// Every piece there or removed on purpose, linked, from the first to a close record of the last; a link by id
    /// alone ([ChainLink::Unproven]) counts.
    pub fn is_whole(&self) -> bool {
        !self.head_cut
            && self.strays.is_empty()
            && self.refused.is_empty()
            && matches!(self.end, ChainEnd::Closed { .. })
            && self.links.iter().all(|l| {
                matches!(
                    l,
                    ChainLink::Linked | ChainLink::Unproven | ChainLink::Removed { .. }
                )
            })
    }
}

/// Order `pieces` of one recording by sequence number and check each link both ways.
pub fn check_chain(pieces: &[PieceSummary]) -> ChainReport {
    let mut idx: Vec<(usize, &PieceSummary)> = pieces.iter().enumerate().collect();
    idx.sort_by_key(|(i, p)| (p.ident.seq, *i));
    let mut order: Vec<(usize, &PieceSummary)> = Vec::with_capacity(idx.len());
    let mut strays = Vec::new();
    for (i, p) in idx {
        let same_seq = order
            .last()
            .is_some_and(|(_, l)| l.ident.seq == p.ident.seq);
        let other_owner = order
            .first()
            .is_some_and(|(_, f)| f.ident.owner != p.ident.owner);
        if same_seq || other_owner {
            strays.push(i);
        } else {
            order.push((i, p));
        }
    }
    let unproven = take_unproven(&mut order);
    let removed = holes_of(&order);
    let links = order
        .iter()
        .zip(order.iter().skip(1))
        .map(|((_, a), (_, b))| link(a, b, &removed))
        .collect();
    let head_removed = order
        .first()
        .and_then(|(_, f)| {
            let ends = removed.ends(0, f.ident.seq.checked_sub(1)?)?;
            ends.leads_to(f.prev, removed.holds(f.ident.seq))
                .then_some(f.ident.seq)
        })
        .unwrap_or(0);
    // a first piece whose head is lost was the chain's first only at sequence number 0
    let head_cut = head_removed == 0
        && order.first().is_some_and(|(_, f)| {
            f.prev.is_some() || (f.head == HeadStatus::Lost && f.ident.seq > 0)
        });
    let end = match order
        .last()
        .map(|(_, l)| l)
        .and_then(|l| l.end.filter(|_| !l.unclosed))
    {
        None => ChainEnd::Unclosed,
        Some((_, _, Some(_))) => ChainEnd::TailCut,
        Some((reason, _, None)) => ChainEnd::Closed { reason },
    };
    let refused = pieces
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p.head, HeadStatus::Refused(_)))
        .map(|(i, _)| i)
        .collect();
    let removed = removed.to_name(|first, last| {
        let from = order.partition_point(|(_, p)| p.ident.seq < first);
        let to = order.partition_point(|(_, p)| p.ident.seq <= last);
        u64::try_from(to.saturating_sub(from)).unwrap_or(u64::MAX)
    });
    ChainReport {
        order: order.into_iter().map(|(i, _)| i).collect(),
        head_cut,
        head_removed,
        links,
        end,
        strays,
        refused,
        unproven,
        removed,
    }
}

/// The holes the closes of `order` name.
fn holes_of(order: &[(usize, &PieceSummary)]) -> Holes {
    Holes::of(order.iter().flat_map(|(_, p)| &p.removed))
}

/// Take the pieces out of `order` that lie in a hole and are not shown to be the pieces removed
/// ([ChainReport::unproven]); their indices.
fn take_unproven(order: &mut Vec<(usize, &PieceSummary)>) -> Vec<usize> {
    let at_hand: Vec<AtHand> = order.iter().map(|(_, p)| p.at_hand()).collect();
    let mut places = holes_of(order).place(&at_hand).into_iter();
    let mut unproven = Vec::new();
    order.retain(|(i, _)| {
        let is_out = places.next() == Some(Place::Unproven);
        if is_out {
            unproven.push(*i);
        }
        !is_out
    });
    unproven
}

impl PieceSummary {
    /// What tells whether the piece is one of a hole's.
    fn at_hand(&self) -> AtHand {
        AtHand {
            seq: self.ident.seq,
            id: self.ident.id,
            prev: self.prev,
            end: self
                .end
                .filter(|_| !self.unclosed)
                .and_then(|(_, hash, next)| Some((hash, next?))),
        }
    }
}

fn link(a: &PieceSummary, b: &PieceSummary, removed: &Holes) -> ChainLink {
    // `order` holds distinct seqs, ascending: b's is past a's
    let missing = b.ident.seq.abs_diff(a.ident.seq).saturating_sub(1);
    // what the rows say of the pieces removed between them; pieces missing otherwise are a gap
    let ends = match missing {
        0 => None,
        _ => match removed.ends(a.ident.seq.saturating_add(1), b.ident.seq.saturating_sub(1)) {
            Some(ends) => Some(ends),
            None => return ChainLink::Gap { missing },
        },
    };
    let Some((_, hash, next)) = a.end.filter(|_| !a.unclosed) else {
        return ChainLink::Unclosed;
    };
    // only a close by a cut names a piece after it: the later one, or the first of the pieces removed between them
    let names_next = match ends {
        None => next == Some(b.ident.id),
        Some(ends) => ends.follows(next, removed.holds(a.ident.seq)),
    };
    if !names_next {
        return ChainLink::Broken;
    }
    if b.head == HeadStatus::Lost {
        return ChainLink::HeadLost;
    }
    if let Some(ends) = ends {
        return if ends.leads_to(b.prev, removed.holds(b.ident.seq)) {
            ChainLink::Removed { pieces: missing }
        } else {
            ChainLink::Broken
        };
    }
    // below Integrity::Full a's hash is absent: b's head is checked by the id it names, never by a zero hash
    let unhashed = a.integrity.is_some_and(|l| l != Integrity::Full);
    match b.prev {
        Some((_, id)) if unhashed && id == a.ident.id => ChainLink::Unproven,
        Some(prev) if !unhashed && prev == (hash, a.ident.id) => ChainLink::Linked,
        _ => ChainLink::Broken,
    }
}
