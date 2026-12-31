//! Every key of a keyed state track as of a tick, over the pieces of a chain ([ChainPieces::keys_at_tick]) or in one
//! ([TapeReader::keys_at_tick]), and the keys that changed between two ticks ([ChainPieces::keys_changed]).
//!
//! The lists come from the index alone: each key's id, place and item hash ([KeyPlace]), no value read. An answer
//! starts at the newest piece that carries the track's keys and has no put later than the tick in the pieces before
//! it ([KeysAtTick::from]). From there on a key's record in force is the one of the largest tick at most the tick
//! asked, of those the last in the chain, as [TapeReader::state_at_tick] says it for one piece.
//!
//! What may be missing is named ([Missing]), never left out in silence. An answer is whole in one of two ways:
//!
//! - [KeysAtTick::is_whole] trusts nothing about the clock: a put lost to damage or in a piece gone may have any tick.
//! - [KeysAtTick::is_whole_if_rising] trusts the caller that the track's ticks never went back over the whole chain.
//!   Then the ticks around a loss say whether it can matter, also for pieces removed.
//!
//! Puts whose ticks go back over a cut follow the carry: a cut carries each key's last written record, and the records
//! before it no longer count once an answer starts at the new piece.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};

use super::state::{Scope, StateIndex};
use super::{ByteSource, Lost, R, ReadError, StateItem, TapeReader};
use crate::index::{IndexEntry, StateEntry};
use crate::piece::{OwnerId, PieceId};
use crate::state::{ItemHash, KeyId, Slot};
use shrink_wrap::prelude::DeserializeShrinkWrap;

use crate::{Describe, FLAG_GROUP, FLAG_WITH_NEXT, Medium, TrackId, TrackNum};

/// The pieces of one chain, oldest first, for the lookups that need more than one of them.
///
/// The pieces may lie in one reader or in one each. Which are missing between them is worked out once, at
/// [Self::new].
#[derive(Debug)]
pub struct ChainPieces<'r, S> {
    pieces: Vec<Held<'r, S>>,
    /// What lies between the pieces and isn't held
    gaps: Vec<Hole>,
    rising: bool,
    /// The stale keys of every piece's carry, by track ([Self::check_carries])
    checked: BTreeMap<(TrackId, OwnerId), Vec<Compared>>,
}

struct Held<'r, S> {
    reader: &'r TapeReader<S>,
    i: usize,
    /// Its place in the chain, None when neither head nor close says it
    seq: Option<u64>,
    /// The piece's head doesn't read
    head_lost: bool,
    /// Nothing of the chain comes before it
    first: bool,
}

impl<S> core::fmt::Debug for Held<'_, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Held")
            .field("i", &self.i)
            .field("seq", &self.seq)
            .field("head_lost", &self.head_lost)
            .field("first", &self.first)
            .finish_non_exhaustive()
    }
}

/// Why pieces don't make a chain.
#[derive(Debug)]
pub enum ChainPiecesError<E> {
    /// A piece doesn't read.
    Read(ReadError<E>),
    /// The piece at this place of the list doesn't come after the one before it: an older one, the same, or one of
    /// another chain.
    NotAfter(usize),
}

impl<E> From<ReadError<E>> for ChainPiecesError<E> {
    fn from(e: ReadError<E>) -> Self {
        Self::Read(e)
    }
}

impl<E: core::fmt::Debug> core::fmt::Display for ChainPiecesError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "a piece of the chain doesn't read: {e}"),
            Self::NotAfter(n) => write!(f, "piece {n} doesn't follow the one before it in a chain"),
        }
    }
}

impl<E: core::error::Error + 'static> core::error::Error for ChainPiecesError<E> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Read(e) => Some(e),
            Self::NotAfter(_) => None,
        }
    }
}

/// Where a key's record lies and what the index says of it: enough to compare two states without reading a value.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct KeyPlace {
    /// The key's id: for a key of at most [KEY_HEAD_LEN](crate::KEY_HEAD_LEN) bytes the whole key.
    pub key: KeyId,
    /// The piece, by its place in the list of [ChainPieces::new].
    pub piece: usize,
    /// The number of the track in that piece.
    pub track: TrackNum,
    /// Where the record's block starts in the piece.
    pub offset: u64,
    /// The hash of the record's key and value, the same for the same key and value in every piece and file.
    pub hash: ItemHash,
    /// The record's tick.
    pub ticks: i64,
    /// The index marks the record a deletion. The record decides ([ChainPieces::read]).
    pub deleted: bool,
    /// The index alone decides that the key has the prefix asked for ([KeySlot::sure](super::KeySlot::sure)).
    pub sure: bool,
}

/// What an answer may miss, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub what: MissingWhat,
    /// It can't change the answer if the track's ticks never went back over the whole chain: the puts read around it
    /// are later than the tick asked, or a carry behind it holds what it held.
    pub settled_if_rising: bool,
}

/// A part of a chain an answer lacks. A piece is named by its place in the list of [ChainPieces::new].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MissingWhat {
    /// Pieces that aren't held: removed, lost or not given. They come before piece `before`; after the last one when
    /// it is the number of pieces held.
    PiecesGone {
        before: usize,
        /// How many, None where nothing says
        pieces: Option<u64>,
    },
    /// The head of piece `piece` doesn't read, and nothing else says that no piece is missing next to it.
    HeadUnread { piece: usize },
    /// The answer starts at piece `piece`, which doesn't carry the keys in force at its start
    /// ([KeysAt::not_carried](super::KeysAt::not_carried)).
    NotCarried { piece: usize },
    /// A stretch of piece `piece` the index doesn't cover, as offsets in the piece.
    Uncovered { piece: usize, range: Range<u64> },
    /// A definition in piece `piece` doesn't read, and the piece's head doesn't name the track: the piece may hold
    /// puts to it.
    TrackUnread { piece: usize },
    /// The piece before `piece` deleted keys that `piece` starts with at an earlier tick: a stale carry, or puts whose
    /// ticks went back.
    StaleCarry { piece: usize },
    /// The pieces from `piece` on weren't read, since a put before them is later than the tick asked
    /// ([ChainPieces::rising]).
    NotRead { piece: usize },
}

/// How far an answer compared the carried keys it starts with to the pieces before.
///
/// A writer of ww_tape 0.17.0 to 0.35.0 could carry an older record of a key over a cut, and only the pieces before
/// tell. The later cuts of such a chain carried it on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CarryCheck {
    /// The answer starts with no carry: the chain's first piece.
    NotNeeded,
    /// Not at all: the piece before isn't held, or one of the two lost bytes.
    Unchecked,
    /// With the piece before alone, which may carry the same stale record.
    PieceBefore,
    /// With every piece held ([ChainPieces::check_carries]), each whole and next to the one before.
    Chain,
}

/// A key a piece carries at an older record than the pieces before hold, see [CarryCheck].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StaleKey {
    pub key: KeyId,
    /// The piece whose carry is stale.
    pub piece: usize,
    /// The record that was in force when the piece was cut.
    pub in_force: KeyPlace,
}

/// Every key of a keyed state track as of a tick, see [ChainPieces::keys_at_tick].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeysAtTick {
    /// Each key's record in force, in key order, deletions among them
    places: Vec<KeyPlace>,
    /// The piece the answer starts at: the keys it carries, then the puts from it on.
    pub from: usize,
    /// The first tick the pieces held can answer for, if the track's ticks never went back: before it, a key that was
    /// deleted or put again may have had a value only the pieces gone hold. [i64::MIN] when the chain's first piece is
    /// held; None when no put after the carry of the oldest piece says a tick, and only the newest state is certain.
    pub known_from: Option<i64>,
    /// What the answer may lack.
    pub missing: Vec<Missing>,
    /// The keys of a stale carry whose newer record the pieces before gave: the answer holds that one.
    pub mended: Vec<StaleKey>,
    pub carry_check: CarryCheck,
}

impl KeysAtTick {
    /// The live keys, in key id order: byte order for keys of at most [KEY_HEAD_LEN](crate::KEY_HEAD_LEN) bytes, by
    /// their first bytes for longer ones. The index's deletion mark decides which live; [ChainPieces::read] checks it
    /// with the record.
    pub fn iter(&self) -> impl Iterator<Item = &KeyPlace> {
        self.places.iter().filter(|p| !p.deleted)
    }

    /// The keys whose record in force the index marks a deletion, as far as the pieces from [Self::from] on hold it.
    pub fn deleted(&self) -> impl Iterator<Item = &KeyPlace> {
        self.places.iter().filter(|p| p.deleted)
    }

    /// Whether nothing can be missing, whatever the ticks of what wasn't read.
    pub fn is_whole(&self) -> bool {
        self.missing.is_empty()
    }

    /// Whether nothing can be missing if the track's ticks never went back over the whole chain, as those of a clock
    /// that counts places in an order. The caller knows its clock: ticks that rise in what reads prove nothing for
    /// what doesn't.
    pub fn is_whole_if_rising(&self) -> bool {
        self.missing.iter().all(|m| m.settled_if_rising)
    }
}

/// The keys with a record in a range of ticks, see [ChainPieces::keys_changed].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeysChanged {
    /// Each key's newest record in the range, in key id order; a deletion is marked so ([KeyPlace::deleted]).
    pub keys: Vec<KeyPlace>,
    /// What the answer may lack.
    pub missing: Vec<Missing>,
}

impl KeysChanged {
    /// As [KeysAtTick::is_whole].
    pub fn is_whole(&self) -> bool {
        self.missing.is_empty()
    }

    /// As [KeysAtTick::is_whole_if_rising].
    pub fn is_whole_if_rising(&self) -> bool {
        self.missing.iter().all(|m| m.settled_if_rising)
    }
}

/// The record of a [KeyPlace] as read, see [ChainPieces::read].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyRead {
    /// The record, an older one of the key where the place's own doesn't read; None when none reads. Its full key is in
    /// [StateItem::keyed].
    pub item: Option<StateItem>,
    /// The piece the record was read from.
    pub piece: usize,
    /// The blocks that didn't read, each with its piece.
    pub lost: Vec<(usize, Lost)>,
    /// The reader's budget ([OpenOptions::state_read_max](super::OpenOptions::state_read_max)) ran out.
    pub spent: bool,
    /// The record read is the one the place names, or a copy of it.
    pub is_named: bool,
    /// The place's deletion mark says other than the record: the index is wrong, and the record decides.
    pub mark_differs: bool,
}

/// A place of a chain, ordered: a piece and past it an offset in it, one more than the offset. 0 is before the piece.
type At = (usize, u64);

#[derive(Clone, Debug)]
struct Hole {
    at: At,
    what: MissingWhat,
}

/// A key's record a carry should have held.
#[derive(Copy, Clone, Debug)]
struct Fix {
    in_force: KeyPlace,
    /// The record carried in its place, None for none
    carried: Option<(i64, ItemHash)>,
}

/// The stale keys of a piece's carry; None where it wasn't compared with the piece before.
type Compared = Option<Vec<Fix>>;

/// The track asked for: by its identity, or by its number in the one piece asked.
#[derive(Copy, Clone, Debug)]
enum Asked {
    Of(TrackId, OwnerId),
    Number(TrackNum),
}

/// One track in the pieces of a chain, as far as a lookup went.
struct Track<'c, 'r, S> {
    chain: &'c ChainPieces<'r, S>,
    /// Its number in each piece
    numbers: Vec<Option<TrackNum>>,
    /// The smallest and largest tick of its records in each piece, from the page rows
    ticks: Vec<Option<(i64, i64)>>,
    /// What lies between the pieces, and the pieces whose number of the track isn't known
    gaps: Vec<Hole>,
}

impl<'r, S: ByteSource> ChainPieces<'r, S> {
    /// The pieces of a chain, oldest first, each as a reader and its number there ([TapeReader::pieces]). A piece that
    /// is missing between them, before or after them is no error: the answers name it.
    ///
    /// # Errors
    ///
    /// A piece doesn't read, or doesn't come after the one before it.
    pub fn new(pieces: &[(&'r TapeReader<S>, usize)]) -> Result<Self, ChainPiecesError<S::Error>> {
        let mut held: Vec<Held<'r, S>> = Vec::with_capacity(pieces.len());
        let mut gaps = Vec::new();
        let mut before: Option<Links> = None;
        for (n, &(reader, i)) in pieces.iter().enumerate() {
            let (piece, links) = reader.links(i)?;
            if let Some(b) = &before
                && !b.may_precede(&links)
            {
                return Err(ChainPiecesError::NotAfter(n));
            }
            if let Some(b) = before.filter(|b| !b.closed) {
                gaps.push(Hole {
                    at: (n.saturating_sub(1), b.end.saturating_add(1)),
                    what: MissingWhat::Uncovered {
                        piece: n.saturating_sub(1),
                        range: b.end..u64::MAX,
                    },
                });
            }
            held.push(piece);
            before = Some(links);
        }
        // a piece between two of known places, as many as fit there, is where it must be
        let known: Vec<(usize, u64)> = held
            .iter()
            .enumerate()
            .filter_map(|(n, p)| Some((n, p.seq?)))
            .collect();
        for pair in known.windows(2) {
            let &[(a, from), (b, to)] = pair else {
                continue;
            };
            if to.checked_sub(from) < Some(super::wide(b.saturating_sub(a))) {
                return Err(ChainPiecesError::NotAfter(b));
            }
            let gone = to
                .saturating_sub(from)
                .saturating_sub(super::wide(b.saturating_sub(a)));
            if gone == 0 {
                continue;
            }
            for n in a.saturating_add(1)..=b {
                gaps.push(Hole {
                    at: (n, 0),
                    what: MissingWhat::PiecesGone {
                        before: n,
                        pieces: (b.saturating_sub(a) == 1).then_some(gone),
                    },
                });
            }
        }
        let first_known = known.first().copied();
        let last_known = known.last().map(|k| k.0);
        for (n, p) in held.iter().enumerate() {
            let past = last_known.is_none_or(|l| n > l);
            let ahead = first_known.is_none_or(|(f, _)| n < f);
            if p.seq.is_none() && !p.first && (past || ahead) {
                gaps.push(Hole {
                    at: (n, 0),
                    what: MissingWhat::HeadUnread { piece: n },
                });
            }
        }
        if let Some((f, seq)) = first_known {
            let before = seq.saturating_sub(super::wide(f));
            if before > 0 && !held.first().is_some_and(|p| p.first) {
                gaps.push(Hole {
                    at: (0, 0),
                    what: MissingWhat::PiecesGone {
                        before: 0,
                        pieces: Some(before),
                    },
                });
            }
        }
        if before.is_some_and(|b| b.goes_on) {
            gaps.push(Hole {
                at: (held.len(), 0),
                what: MissingWhat::PiecesGone {
                    before: held.len(),
                    pieces: None,
                },
            });
        }
        Ok(Self {
            pieces: held,
            gaps,
            rising: false,
            checked: BTreeMap::new(),
        })
    }

    /// Read less, trusting that the ticks of the tracks asked for never went back over the whole chain.
    ///
    /// A lookup then stops at the first piece with a put later than the tick before it. What it left out is
    /// [MissingWhat::NotRead], so only [KeysAtTick::is_whole_if_rising] tells whether the answer is whole.
    #[must_use]
    pub fn rising(mut self) -> Self {
        self.rising = true;
        self
    }

    /// Every key of the keyed state track of id `track` and owner `owner` that starts with `prefix` (empty for all),
    /// with its record in force at `tick`: the one of the largest tick at most `tick`, of those the last in the chain.
    /// [i64::MAX] gives the newest state. None when no piece held defines the track.
    ///
    /// Reads the index of the pieces from [KeysAtTick::from] on that hold a put of the track at or before `tick`, that
    /// of the piece before for [CarryCheck::PieceBefore], and where the chain's start isn't held, that of its oldest
    /// piece. No value is read: [Self::read] reads one.
    pub fn keys_at_tick(
        &self,
        track: TrackId,
        owner: OwnerId,
        prefix: &[u8],
        tick: i64,
    ) -> R<Option<KeysAtTick>, S> {
        match self.track(Asked::Of(track, owner))? {
            Some(t) => {
                let checked = self.checked.get(&(track, owner));
                Ok(Some(t.keys_at_tick(checked, prefix, tick)?))
            }
            None => Ok(None),
        }
    }

    /// The keys of the keyed state track of id `track` and owner `owner` that start with `prefix` and have a record
    /// whose tick lies in `ticks`, each with the newest such record: what two answers of [Self::keys_at_tick] at
    /// `ticks.start() - 1` and `ticks.end()` can differ in. A key put back to the value it had is among them. None when
    /// no piece held defines the track.
    ///
    /// Only the index of pieces with a put in `ticks` is read.
    pub fn keys_changed(
        &self,
        track: TrackId,
        owner: OwnerId,
        prefix: &[u8],
        ticks: RangeInclusive<i64>,
    ) -> R<Option<KeysChanged>, S> {
        match self.track(Asked::Of(track, owner))? {
            Some(t) => Ok(Some(t.keys_changed(prefix, &ticks)?)),
            None => Ok(None),
        }
    }

    /// Compare what each piece carries of the track with the pieces before it, over the whole chain, and answer from
    /// then on with the records that were in force ([CarryCheck::Chain]). The stale keys found, by piece.
    ///
    /// Worth its cost once per chain that ww_tape 0.17.0 to 0.35.0 may have written: it reads the track's index in every
    /// piece held.
    pub fn check_carries(&mut self, track: TrackId, owner: OwnerId) -> R<Vec<StaleKey>, S> {
        let Some(t) = self.track(Asked::Of(track, owner))? else {
            return Ok(Vec::new());
        };
        let fixes = t.fixes(0..self.pieces.len())?;
        let stale = (0..)
            .zip(&fixes)
            .flat_map(|(n, f)| stale_keys(n, f.as_deref().unwrap_or_default()))
            .collect();
        self.checked.insert((track, owner), fixes);
        Ok(stale)
    }

    /// The record `place` names, read from its piece; an older record of the key, also from a piece before, where it
    /// doesn't read ([KeyRead::is_named]).
    pub fn read(&self, place: &KeyPlace) -> R<KeyRead, S> {
        let mut out = KeyRead::default();
        let Some(first) = self.pieces.get(place.piece) else {
            return Err(ReadError::NoPiece(place.piece));
        };
        let mut before = place.offset.saturating_add(1);
        for n in (0..=place.piece).rev() {
            let Some(p) = self.pieces.get(n) else {
                continue;
            };
            let number = if n == place.piece {
                Some(place.track)
            } else {
                match first.reader.identity(first.i, place.track)? {
                    Some((id, owner)) => p.reader.number_of(p.i, id, owner)?.0,
                    None => None,
                }
            };
            let Some(track) = number else { continue };
            let slot = Slot::Keyed {
                track,
                key: place.key,
            };
            let ix = p.reader.state_index(p.i, Scope::Track(track))?;
            let mut older: Vec<&(IndexEntry, StateEntry)> = ix
                .of_slot(slot, before)
                .filter(|(_, s)| s.ticks <= place.ticks)
                .collect();
            older.sort_by_key(|(e, s)| core::cmp::Reverse((s.ticks, e.offset)));
            let found = p.reader.first_good(p.i, &older)?;
            out.lost.extend(found.lost.into_iter().map(|l| (n, l)));
            out.spent |= found.spent;
            before = u64::MAX;
            if let Some(item) = found.item {
                out.piece = n;
                out.is_named =
                    item.hash == place.hash && item.at.is_some_and(|t| t.ticks == place.ticks);
                let ends = item.keyed().is_some_and(|k| k.value.is_none());
                out.mark_differs = out.is_named && ends != place.deleted;
                out.item = Some(item);
                break;
            }
            if out.spent {
                break;
            }
        }
        Ok(out)
    }

    fn track(&self, asked: Asked) -> R<Option<Track<'_, 'r, S>>, S> {
        let mut numbers = Vec::with_capacity(self.pieces.len());
        let mut ticks = Vec::with_capacity(self.pieces.len());
        let mut gaps = self.gaps.clone();
        for (n, p) in self.pieces.iter().enumerate() {
            let number = match asked {
                Asked::Number(number) => Some(number),
                Asked::Of(id, owner) => {
                    let (number, read) = p.reader.number_of(p.i, id, owner)?;
                    if number.is_none() && !read {
                        gaps.push(Hole {
                            at: (n, 1),
                            what: MissingWhat::TrackUnread { piece: n },
                        });
                    }
                    number
                }
            };
            let mut span: Option<(i64, i64)> = None;
            if let Some(number) = number {
                for page in p.reader.state_pages(p.i, number)? {
                    let (lo, hi) = span.unwrap_or((i64::MAX, i64::MIN));
                    span = Some((lo.min(page.row.first_tick), hi.max(page.row.last_tick)));
                }
            }
            numbers.push(number);
            ticks.push(span);
        }
        let found = Track {
            chain: self,
            numbers,
            ticks,
            gaps,
        };
        let defined = found.numbers.iter().any(Option::is_some) || !found.holes()?.is_empty();
        Ok(defined.then_some(found))
    }
}

impl<S: ByteSource> Track<'_, '_, S> {
    /// The track's entries in piece `n`, with its number there.
    fn index(&self, n: usize) -> R<Option<(TrackNum, Arc<StateIndex>)>, S> {
        let (Some(p), Some(number)) = (
            self.chain.pieces.get(n),
            self.numbers.get(n).copied().flatten(),
        ) else {
            return Ok(None);
        };
        Ok(Some((
            number,
            p.reader.state_index(p.i, Scope::Track(number))?,
        )))
    }

    /// What isn't held or doesn't read, by its place. A damaged page of an index is known once a lookup met it, so
    /// this comes after the entries an answer needs are read.
    fn holes(&self) -> R<Vec<Hole>, S> {
        let mut holes = self.gaps.clone();
        for (n, p) in self.chain.pieces.iter().enumerate() {
            let mut lacks = p.reader.uncovered(p.reader.piece(p.i)?, 0..u64::MAX)?;
            if let Some(past) = p.reader.unread_past(p.i)?
                && lacks.last().is_none_or(|l| l.end != u64::MAX)
            {
                lacks.push(past);
            }
            for range in lacks {
                holes.push(Hole {
                    at: (n, range.start.saturating_add(1)),
                    what: MissingWhat::Uncovered { piece: n, range },
                });
            }
        }
        holes.sort_by_key(|h| h.at);
        Ok(holes)
    }

    /// Whether piece `n` holds every key in force at its start.
    fn carries(&self, n: usize) -> R<bool, S> {
        let Some(p) = self.chain.pieces.get(n) else {
            return Ok(false);
        };
        if p.first {
            return Ok(true);
        }
        if p.head_lost {
            return Ok(false);
        }
        if let Some(number) = self.numbers.get(n).copied().flatten() {
            return Ok(!p.reader.keys_not_carried(p.i, number)?);
        }
        // no row and no definition: the track has no records before, unless the head doubts it
        let head = p.reader.head(p.i)?.head.as_ref();
        Ok(head.is_some_and(|(h, _)| !h.unlisted_keys_unknown))
    }

    /// The largest tick of the track in the pieces before `n`.
    fn newest_before(&self, n: usize) -> Option<i64> {
        let held = self.ticks.get(..n).unwrap_or_default();
        held.iter().flatten().map(|t| t.1).max()
    }

    /// Whether a record before `at` is later than `tick`.
    fn later_before(&self, at: At, tick: i64) -> R<bool, S> {
        if self.newest_before(at.0).is_some_and(|t| t > tick) {
            return Ok(true);
        }
        let here = self.ticks.get(at.0).copied().flatten();
        if at.1 == 0 || here.is_none_or(|t| t.1 <= tick) {
            return Ok(false);
        }
        let Some((_, ix)) = self.index(at.0)? else {
            return Ok(false);
        };
        Ok(ix
            .entries()
            .iter()
            .take_while(|(e, _)| e.offset < at.1)
            .any(|(_, s)| s.ticks > tick))
    }

    /// The tick of the first put known to be made after place `at`: no copy of an older one, and none of a carry.
    fn first_put_after(&self, at: At) -> R<Option<i64>, S> {
        // a copy of a put lost inside a piece can't be told from a put: only the pieces after one say
        let from = at.0.saturating_add(usize::from(at.1 > 0));
        for n in from..self.chain.pieces.len() {
            if !self.carries(n)? {
                continue;
            }
            if let Some(t) = self.first_own_put(n)? {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    /// The tick of the first put past the carry of piece `n`, which carries the keys: found by halves over the
    /// blocks of the track, so a later one where blocks after the carry look like it.
    fn first_own_put(&self, n: usize) -> R<Option<i64>, S> {
        let (Some(p), Some((_, ix))) = (self.chain.pieces.get(n), self.index(n)?) else {
            return Ok(None);
        };
        let blocks: Vec<u64> = {
            let mut b: Vec<u64> = ix.entries().iter().map(|(e, _)| e.offset).collect();
            b.dedup();
            b
        };
        let (mut lo, mut hi) = (0, blocks.len());
        if p.first {
            hi = 0;
        }
        while lo < hi {
            let mid = lo.midpoint(hi);
            match blocks.get(mid) {
                Some(at) if self.is_carried(n, Some(*at))? => lo = mid.saturating_add(1),
                _ => hi = mid,
            }
        }
        let Some(from) = blocks.get(lo).copied() else {
            return Ok(None);
        };
        let mut newest: BTreeMap<Slot, (i64, ItemHash)> = BTreeMap::new();
        for (e, s) in ix.entries() {
            let was = newest.insert(s.slot, (s.ticks, s.hash));
            if e.offset >= from && was != Some((s.ticks, s.hash)) {
                return Ok(Some(s.ticks));
            }
        }
        Ok(None)
    }

    /// Whether the block at `at` in piece `n` looks like one of a carry: it belongs with the next and is of no group
    /// (`TapeReader::carry_end`). One that doesn't read counts as one.
    fn is_carried(&self, n: usize, at: Option<u64>) -> R<bool, S> {
        let (Some(p), Some(at)) = (self.chain.pieces.get(n), at) else {
            return Ok(false);
        };
        let info = p.reader.piece(p.i)?;
        let read = p
            .reader
            .good_block(info.start.saturating_add(at), info.end)?;
        Ok(read.map_or(true, |(b, _)| {
            b.block().flags & (FLAG_WITH_NEXT | FLAG_GROUP) == FLAG_WITH_NEXT
        }))
    }

    /// The records of the track in piece `n`, one per key: the best by `rank` of those `takes` takes.
    fn best<K: Ord>(
        &self,
        n: usize,
        prefix: &[u8],
        takes: impl Fn(&StateEntry) -> bool,
        rank: impl Fn(&KeyPlace) -> K,
    ) -> R<Vec<KeyPlace>, S> {
        let Some((track, ix)) = self.index(n)? else {
            return Ok(Vec::new());
        };
        let mut out: Vec<KeyPlace> = Vec::new();
        for (key, (e, s), sure) in ix.keyed(track, prefix).filter(|(_, (_, s), _)| takes(s)) {
            let place = KeyPlace {
                key,
                piece: n,
                track,
                offset: e.offset,
                hash: s.hash,
                ticks: s.ticks,
                deleted: s.deleted,
                sure,
            };
            match out.last_mut() {
                Some(last) if last.key == key => {
                    if rank(&place) >= rank(last) {
                        *last = place;
                    }
                }
                _ => out.push(place),
            }
        }
        Ok(out)
    }

    /// The stale keys of the carries of pieces `pieces`, by piece, each piece compared with the state the ones before
    /// it in the range end in.
    fn fixes(&self, pieces: Range<usize>) -> R<Vec<Compared>, S> {
        let mut state: BTreeMap<KeyId, KeyPlace> = BTreeMap::new();
        let mut out = Vec::with_capacity(pieces.len());
        let first = pieces.start;
        for n in pieces.clone() {
            self.index(n)?;
        }
        let holes = self.holes()?;
        for n in pieces {
            let mut fixes = Vec::new();
            // both pieces whole and next to each other: a record lost in either would look like a stale one
            let apart = holes
                .iter()
                .any(|h| h.at.0 == n || (h.at.0.saturating_add(1) == n && h.at.1 > 0));
            let carries = self.carries(n)?;
            let compared = n > first && !apart;
            if compared && carries {
                let start = self.best(n, b"", |_| true, |p| core::cmp::Reverse(p.offset))?;
                fixes = stale_in(&state, &start);
                // a put past the carry brings a deleted key back at whatever tick
                let mut kept = Vec::with_capacity(fixes.len());
                for f in fixes {
                    let at = start.iter().find(|p| p.key == f.in_force.key);
                    if !f.in_force.deleted || self.is_carried(n, at.map(|p| p.offset))? {
                        kept.push(f);
                    }
                }
                fixes = kept;
            }
            if apart || (carries && fixes.is_empty()) {
                // the piece says the whole state itself, or the one before says nothing certain of it
                state.clear();
            }
            for p in self.best(n, b"", |_| true, |p| p.offset)? {
                let stale = fixes
                    .iter()
                    .any(|f| f.in_force.key == p.key && f.carried == Some((p.ticks, p.hash)));
                if !stale {
                    state.insert(p.key, p);
                }
            }
            out.push(compared.then_some(fixes));
        }
        Ok(out)
    }

    /// The stale keys piece `start` carries, and how far that was compared.
    fn stale_at(
        &self,
        checked: Option<&Vec<Compared>>,
        start: usize,
        carries: bool,
    ) -> R<(CarryCheck, Vec<Fix>), S> {
        if self.chain.pieces.get(start).is_some_and(|p| p.first) {
            return Ok((CarryCheck::NotNeeded, Vec::new()));
        }
        if !carries || start == 0 {
            return Ok((CarryCheck::Unchecked, Vec::new()));
        }
        let mut how = CarryCheck::PieceBefore;
        let found = if let Some(all) = checked {
            let upto = all.get(1..=start).unwrap_or_default();
            if upto.iter().all(Option::is_some) {
                how = CarryCheck::Chain;
            }
            all.get(start).cloned().flatten()
        } else {
            let pair = start.saturating_sub(1)..start.saturating_add(1);
            self.fixes(pair)?.pop().flatten()
        };
        Ok(found.map_or((CarryCheck::Unchecked, Vec::new()), |f| (how, f)))
    }

    fn keys_at_tick(
        &self,
        checked: Option<&Vec<Compared>>,
        prefix: &[u8],
        tick: i64,
    ) -> R<KeysAtTick, S> {
        let pieces = self.chain.pieces.len();
        let mut from = None;
        for n in (0..pieces).rev() {
            if self.newest_before(n).is_none_or(|t| t <= tick) && self.carries(n)? {
                from = Some(n);
                break;
            }
        }
        let start = from.unwrap_or(0);
        let mut missing = Vec::new();
        if from.is_none() && pieces > 0 {
            missing.push(Missing {
                what: MissingWhat::NotCarried { piece: 0 },
                settled_if_rising: false,
            });
        }
        let (carry_check, mut fixes) = self.stale_at(checked, start, from.is_some())?;
        fixes.retain(|f| f.in_force.key.has_prefix(prefix) != Some(false));
        let stale: BTreeMap<KeyId, Option<(i64, ItemHash)>> =
            fixes.iter().map(|f| (f.in_force.key, f.carried)).collect();
        if fixes.iter().any(|f| f.in_force.deleted) {
            missing.push(Missing {
                what: MissingWhat::StaleCarry { piece: start },
                settled_if_rising: true,
            });
        }
        let rank = |p: &KeyPlace| (p.ticks, p.piece, p.offset);
        let mut places: Vec<KeyPlace> = fixes
            .iter()
            .map(|f| KeyPlace {
                sure: f.in_force.key.has_prefix(prefix) == Some(true),
                ..f.in_force
            })
            .collect();
        places.sort_by_key(|p| p.key);
        for n in start..pieces {
            if self.chain.rising && n > start && self.newest_before(n).is_some_and(|t| t > tick) {
                missing.push(Missing {
                    what: MissingWhat::NotRead { piece: n },
                    settled_if_rising: true,
                });
                break;
            }
            if self
                .ticks
                .get(n)
                .copied()
                .flatten()
                .is_none_or(|t| t.0 > tick)
            {
                continue;
            }
            let mut here = self.best(n, prefix, |s| s.ticks <= tick, rank)?;
            if n == start && !stale.is_empty() {
                // the record in force is of a tick no smaller, and hides any older one of the key here too
                here.retain(|p| stale.get(&p.key) != Some(&Some((p.ticks, p.hash))));
            }
            places = merged(places, here, rank);
        }
        // at the last tick of all, the piece the answer starts at is certain, and what it carries is whole
        for h in self.holes()? {
            let before = h.at <= (start, 0);
            if before && tick == i64::MAX && from.is_some() {
                continue;
            }
            let settled = if before && from.is_some() {
                self.first_put_after(h.at)?.is_some_and(|t| t <= tick)
            } else {
                self.later_before(h.at, tick)?
            };
            missing.push(Missing {
                what: h.what,
                settled_if_rising: settled,
            });
        }
        let known_from = if self.chain.pieces.first().is_some_and(|p| p.first) {
            Some(i64::MIN)
        } else {
            self.first_put_after((0, 0))?
        };
        Ok(KeysAtTick {
            places,
            from: start,
            known_from,
            missing,
            mended: stale_keys(start, &fixes).collect(),
            carry_check,
        })
    }

    fn keys_changed(&self, prefix: &[u8], ticks: &RangeInclusive<i64>) -> R<KeysChanged, S> {
        let (from, to) = (*ticks.start(), *ticks.end());
        let rank = |p: &KeyPlace| (p.ticks, p.piece, p.offset);
        let mut keys = Vec::new();
        let mut missing = Vec::new();
        for n in 0..self.chain.pieces.len() {
            if self.chain.rising && self.newest_before(n).is_some_and(|t| t > to) {
                missing.push(Missing {
                    what: MissingWhat::NotRead { piece: n },
                    settled_if_rising: true,
                });
                break;
            }
            let span = self.ticks.get(n).copied().flatten();
            if span.is_none_or(|(lo, hi)| lo > to || hi < from) {
                continue;
            }
            let here = self.best(n, prefix, |s| ticks.contains(&s.ticks), rank)?;
            keys = merged(keys, here, rank);
        }
        for h in self.holes()? {
            let settled = self.later_before(h.at, to)?
                || self.first_put_after(h.at)?.is_some_and(|t| t < from);
            missing.push(Missing {
                what: h.what,
                settled_if_rising: settled,
            });
        }
        Ok(KeysChanged { keys, missing })
    }
}

/// The keys of `state` that `start`, the first record of each key in the piece after, holds at an older record or not
/// at all. A first record later than the one in the state is a put of the piece's own.
fn stale_in(state: &BTreeMap<KeyId, KeyPlace>, start: &[KeyPlace]) -> Vec<Fix> {
    let mut out = Vec::new();
    for (key, was) in state {
        let first = start
            .binary_search_by_key(key, |p| p.key)
            .ok()
            .and_then(|k| start.get(k));
        let stale = match first {
            None => !was.deleted,
            Some(f) if was.deleted => !f.deleted && f.ticks < was.ticks,
            Some(f) => f.ticks < was.ticks || (f.ticks == was.ticks && f.hash != was.hash),
        };
        if stale {
            out.push(Fix {
                in_force: *was,
                carried: first.map(|f| (f.ticks, f.hash)),
            });
        }
    }
    out
}

fn stale_keys(piece: usize, fixes: &[Fix]) -> impl Iterator<Item = StaleKey> {
    fixes.iter().map(move |f| StaleKey {
        key: f.in_force.key,
        piece,
        in_force: f.in_force,
    })
}

/// Two lists in key order as one, of a key in both the one `rank` puts higher.
fn merged<K: Ord>(
    a: Vec<KeyPlace>,
    b: Vec<KeyPlace>,
    rank: impl Fn(&KeyPlace) -> K,
) -> Vec<KeyPlace> {
    if a.is_empty() {
        return b;
    }
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    let (mut a, mut b) = (a.into_iter().peekable(), b.into_iter().peekable());
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x.key == y.key => {
                let higher = if rank(y) >= rank(x) { *y } else { *x };
                a.next();
                b.next();
                Some(higher)
            }
            (Some(x), Some(y)) if y.key < x.key => b.next(),
            (Some(_), _) => a.next(),
            (None, _) => b.next(),
        };
        match next {
            Some(p) => out.push(p),
            None => return out,
        }
    }
}

/// What the head and the close of a piece say of the ones next to it.
struct Links {
    seq: Option<u64>,
    id: Option<PieceId>,
    owner: Option<OwnerId>,
    prev: Option<PieceId>,
    /// It ends at a close in force
    closed: bool,
    /// Its close names a next piece
    goes_on: bool,
    /// Where its good bytes end, in the piece
    end: u64,
}

impl Links {
    /// Whether nothing known speaks against a piece of `next` coming after this one.
    fn may_precede(&self, next: &Self) -> bool {
        let same = self.owner.zip(next.owner).is_none_or(|(a, b)| a == b);
        let Some((a, b)) = self.seq.zip(next.seq) else {
            return same;
        };
        let adjacent = a.checked_add(1) == Some(b);
        let named = self.id.zip(next.prev).is_none_or(|(id, prev)| id == prev);
        same && a < b && (!adjacent || named)
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// Every key of keyed state track `track` in piece `i` that starts with `prefix`, with its record in force at
    /// `tick`, from the index alone: [ChainPieces::keys_at_tick] of this piece. A piece after another says that pieces
    /// are missing, and [KeysAtTick::known_from] from which tick on it answers alone.
    pub fn keys_at_tick(
        &self,
        i: usize,
        track: TrackNum,
        prefix: &[u8],
        tick: i64,
    ) -> R<KeysAtTick, S> {
        let (piece, links) = self.links(i)?;
        let mut gaps = Vec::new();
        if !piece.first {
            gaps.push(Hole {
                at: (0, 0),
                what: match piece.seq {
                    Some(n) => MissingWhat::PiecesGone {
                        before: 0,
                        pieces: Some(n),
                    },
                    None => MissingWhat::HeadUnread { piece: 0 },
                },
            });
        }
        if links.goes_on {
            gaps.push(Hole {
                at: (1, 0),
                what: MissingWhat::PiecesGone {
                    before: 1,
                    pieces: None,
                },
            });
        }
        let one = ChainPieces {
            pieces: vec![piece],
            gaps,
            rising: false,
            checked: BTreeMap::new(),
        };
        match one.track(Asked::Number(track))? {
            Some(t) => t.keys_at_tick(None, prefix, tick),
            None => Err(ReadError::NoPiece(i)),
        }
    }

    /// The bytes of a file past piece `i` that belong to no piece: they may have held puts appended to it, also where
    /// they are blank. None on a raw medium, whose bytes past the data are old or blank.
    fn unread_past(&self, i: usize) -> R<Option<Range<u64>>, S> {
        let p = self.piece(i)?;
        let next = i.checked_add(1).and_then(|n| self.pieces.get(n));
        let to = next.map_or(self.len, |n| n.start);
        let end = p.end.saturating_sub(p.start);
        Ok((self.medium == Medium::File && p.end < to).then_some(end..u64::MAX))
    }

    fn links(&self, i: usize) -> R<(Held<'_, S>, Links), S> {
        let info = self.piece(i)?;
        let read = self.head(i)?.head.is_some();
        let summary = self.summary(i)?;
        let ident = summary.as_ref().map(|s| s.ident);
        let headless = !read && self.is_headless(info)?;
        let end = summary
            .as_ref()
            .and_then(|s| s.end.map(|e| (e, s.unclosed)));
        let links = Links {
            seq: ident.map(|d| d.seq),
            id: ident.map(|d| d.id),
            owner: ident.map(|d| d.owner),
            prev: summary.as_ref().and_then(|s| s.prev).map(|p| p.1),
            closed: matches!(end, Some((_, false))),
            goes_on: matches!(end, Some(((_, _, Some(_)), false))),
            end: info.end.saturating_sub(info.start),
        };
        let held = Held {
            reader: self,
            i,
            seq: links.seq,
            head_lost: !read && !headless,
            first: headless || links.seq == Some(0),
        };
        Ok((held, links))
    }

    /// The number of the track of `id` and `owner` in piece `i`, and whether every definition that may say so read.
    fn number_of(&self, i: usize, id: TrackId, owner: OwnerId) -> R<(Option<TrackNum>, bool), S> {
        if let Some((_, rows)) = &self.head(i)?.head
            && let Some(row) = rows.iter().find(|r| r.track_id == id && r.owner == owner)
        {
            return Ok((Some(row.track_number), true));
        }
        let defs = self.definitions_at(i, u64::MAX)?;
        let read = defs.is_whole();
        Ok((defs.track_number(id, owner.0), read))
    }

    /// The id and the owner of track `track` in piece `i`.
    fn identity(&self, i: usize, track: TrackNum) -> R<Option<(TrackId, OwnerId)>, S> {
        if let Some((_, rows)) = &self.head(i)?.head
            && let Some(row) = rows.iter().find(|r| r.track_number == track)
        {
            return Ok(Some((row.track_id, row.owner)));
        }
        let defs = self.definitions_at(i, u64::MAX)?;
        let Some(item) = defs.items.get(&Slot::Track { number: track }) else {
            return Ok(None);
        };
        Ok(match Describe::from_ww_bytes(&item.item) {
            Ok(Describe::Track(t)) => Some((t.id(), OwnerId(t.owner))),
            _ => None,
        })
    }
}
