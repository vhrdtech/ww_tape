//! State lookups: the record of a slot in force at a place, an item by its hash, every definition in force at a
//! place; see [state](crate::state).
//!
//! A lookup goes by the index's entries of state records ([StateEntry]), sorted by slot and by hash once per piece
//! and kept in the reader's cache, at most [STATE_CACHE_MAX] entries over all pieces (a setting), the least recently
//! used piece out first. A lookup of a definition reads the definitions' lists alone, one of a state track's records
//! that track's lists alone ([ListKey::state_track](crate::index::ListKey::state_track)); one by hash reads every
//! state entry, and so does a lookup whose record is of a group of puts, to find the group's blocks. A lookup goes
//! to the newest entry of the slot whose block starts before the place, then the next older
//! when that block doesn't read or its record isn't the one the entry names. What didn't read is listed ([Lost]), and
//! so are the stretches between the record and the place the index doesn't cover (gaps a scan read past, what lies
//! past a cut): a record there may be newer. Damage is never an error. A lookup reads each block once and spends at
//! most [STATE_READ_MAX] bytes (a setting), coded, decoded and held; it keeps only the records it may return. A coded
//! body's decoded length is charged before it is decoded. A lookup whose budget runs out stops there and says so
//! ([Lookup::spent]): that is not damage, and no block is listed lost for it.
//!
//! A lookup by tick ([TapeReader::state_at_tick]) reads the pages of the state track's puts whose rows reach the
//! tick ([TapeReader::state_pages]), newest tick first, and stops where no page left can hold a newer one.
//!
//! A keyed state track's keys are slots of their own ([Slot::Keyed]), sorted by [KeyId]: a key's records and a key
//! range are found from the index ([TapeReader::key_entries], [TapeReader::key_slots]), and only the records a lookup
//! returns are read ([TapeReader::key_at], [TapeReader::key_history], [TapeReader::keys_at]). A record whose full
//! key isn't the one looked up, a key of the same [KeyId], is passed over, not lost.

use crate::TrackId;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};
use shrink_wrap::prelude::DeserializeShrinkWrap;

use super::group_walk::{At, Group, Groups, Seen};
use super::pages::{IndexPage, Lists};
use super::{ByteSource, PieceInfo, R, ReadError, TapeReader, in_order, wide};
use crate::TrackNum;
use crate::group_marks::Marks;
use crate::index::{IndexEntry, STATE_TRACK_ID, StateEntry};
use crate::piece::TrackStart;
use crate::state::{ItemHash, KeyId, KeyedItem, Slot};
use crate::{Block, ClockTime};

/// Most bytes one lookup spends by default ([OpenOptions::state_read_max](super::OpenOptions::state_read_max)): the
/// coded bytes it reads, the decoded bodies and the records it keeps.
pub const STATE_READ_MAX: exact_units::Bytes<u64> = exact_units::Bytes::new(1 << 30);

/// Most state entries a reader keeps sorted over all its pieces by default
/// ([OpenOptions::state_cache_max](super::OpenOptions::state_cache_max)): two pieces at the default cap
/// ([STATE_ENTRIES_MAX](crate::index::STATE_ENTRIES_MAX)).
///
/// A piece with more is sorted again for each lookup.
pub const STATE_CACHE_MAX: exact_units::Count<exact_units::units::Entry, u64> =
    exact_units::Count::new(1 << 21);

/// A reader's sorted state entries by piece and scope, at most `max` entries over all pieces, the least recently used
/// out first.
#[derive(Debug)]
pub(super) struct StateCache {
    max: usize,
    #[cfg(feature = "std")]
    held: std::sync::Mutex<Cached>,
    #[cfg(not(feature = "std"))]
    held: core::cell::RefCell<Cached>,
}

/// What a [StateCache] holds.
#[derive(Debug, Default)]
struct Cached {
    /// Entries held over all pieces
    entries: usize,
    /// Counts lookups: a piece's last use
    uses: u64,
    /// By piece start and scope: its last use and its sorted entries
    pieces: BTreeMap<(u64, Scope), (u64, Arc<StateIndex>)>,
}

impl StateCache {
    pub(super) fn new(max: usize) -> Self {
        Self {
            max,
            held: Default::default(),
        }
    }

    #[cfg_attr(
        feature = "std",
        expect(
            clippy::expect_used,
            reason = "a poisoned lock panics: nothing that can panic runs while the cache is held"
        )
    )]
    fn with<T>(&self, f: impl FnOnce(&mut Cached) -> T) -> T {
        #[cfg(feature = "std")]
        let mut held = self
            .held
            .lock()
            .expect("nothing panics while the state cache is held");
        #[cfg(not(feature = "std"))]
        let mut held = self.held.borrow_mut();
        f(&mut held)
    }

    /// The sorted entries of `scope` of the piece starting at `start`, if held: now their most recent use.
    fn get(&self, start: u64, scope: Scope) -> Option<Arc<StateIndex>> {
        self.with(|c| {
            c.uses = c.uses.wrapping_add(1);
            let uses = c.uses;
            let (used, ix) = c.pieces.get_mut(&(start, scope))?;
            *used = uses;
            Some(Arc::clone(ix))
        })
    }

    /// Hold `ix` for `scope` of the piece starting at `start`, the least recently used out to make room; not held
    /// when it alone is over the budget. Another thread's entries for the piece, put meanwhile, are the same.
    fn put(&self, start: u64, scope: Scope, ix: StateIndex) -> Arc<StateIndex> {
        let ix = Arc::new(ix);
        let n = ix.entries.len();
        if n > self.max {
            return ix;
        }
        self.with(|c| {
            c.uses = c.uses.wrapping_add(1);
            let uses = c.uses;
            if let Some((used, held)) = c.pieces.get_mut(&(start, scope)) {
                *used = uses;
                return Arc::clone(held);
            }
            while c.entries.saturating_add(n) > self.max {
                let Some(oldest) = c
                    .pieces
                    .iter()
                    .min_by_key(|(_, (used, _))| *used)
                    .map(|(k, _)| *k)
                else {
                    break;
                };
                if let Some((_, gone)) = c.pieces.remove(&oldest) {
                    c.entries = c.entries.saturating_sub(gone.entries.len());
                }
            }
            c.entries = c.entries.saturating_add(n);
            c.pieces.insert((start, scope), (uses, Arc::clone(&ix)));
            ix
        })
    }

    /// The entries held over all pieces, and the starts of the pieces held.
    #[cfg(test)]
    pub(super) fn held(&self) -> (usize, Vec<u64>) {
        self.with(|c| {
            (
                c.entries,
                c.pieces.keys().map(|(start, _)| *start).collect(),
            )
        })
    }
}

/// Which state entries of a piece an index sorts: the lists it reads.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Scope {
    /// Every state entry.
    All,
    /// The definitions, the records of track 0.
    Definitions,
    /// The records of one state track, keyed or not.
    Track(TrackNum),
}

impl Scope {
    /// The scope that lists the records of `slot`.
    fn of(slot: Slot) -> Self {
        match slot {
            Slot::State { track } | Slot::Keyed { track, .. } => Self::Track(track),
            _ => Self::Definitions,
        }
    }
}

/// A state record as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateItem {
    pub slot: Slot,
    pub hash: ItemHash,
    /// Where its block starts in the piece.
    pub offset: u64,
    /// Its time, None on track 0.
    pub at: Option<ClockTime>,
    pub item: Vec<u8>,
}

impl StateItem {
    /// The key and the value or deletion of a keyed state record; None for another slot's record.
    pub fn keyed(&self) -> Option<KeyedItem<'_>> {
        match self.slot {
            Slot::Keyed { .. } => KeyedItem::read(&self.item).ok(),
            _ => None,
        }
    }
}

/// Every record of one key behind a place, see [TapeReader::key_history].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// The key's records that read, newest first: values and deletions.
    pub items: Vec<StateItem>,
    /// The blocks of the key's records that didn't read.
    pub lost: Vec<Lost>,
    /// Stretches of the piece before the place that the index doesn't cover: a record of the key there is not among
    /// the items.
    pub uncovered: Vec<Range<u64>>,
    /// The lookup's budget ran out: older records were not read.
    pub spent: bool,
}

impl History {
    /// Whether every record of the key in this piece behind the place is among the items. Records in the pieces
    /// before never are: [TapeReader::key_at] says whether the piece may lack the key's newest one
    /// ([Lookup::not_carried]).
    pub fn is_whole(&self) -> bool {
        self.lost.is_empty() && self.uncovered.is_empty() && !self.spent
    }
}

/// A key of a keyed state track as the index lists it, see [TapeReader::key_slots].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct KeySlot {
    pub key: KeyId,
    /// The entry of the key's newest record: where its block starts and the item's hash.
    pub entry: IndexEntry,
    /// The index alone decides that the key has the prefix asked for: false for a prefix longer than the key head
    /// that the head matches, which only the key read from the record decides.
    pub sure: bool,
}

/// The value of every key of a keyed state track in force at a place, see [TapeReader::keys_at].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeysAt {
    /// Each key's newest record, by key: the keys whose newest record is a deletion are not among them.
    pub items: BTreeMap<Vec<u8>, StateItem>,
    /// The blocks that didn't read: their keys may hold an older value, or none.
    pub lost: Vec<Lost>,
    /// Stretches of the piece before the place that the index doesn't cover: a key's record there is not among the
    /// items.
    pub uncovered: Vec<Range<u64>>,
    /// The lookup's budget ran out: the keys not yet read are not among the items.
    pub spent: bool,
    /// The piece doesn't carry the keys in force at its start: its head's row of the track isn't marked
    /// [TrackStart::keys_carried], or the carry the mark promises didn't arrive (a crash tore it or came before it). A
    /// key whose records lie only in the pieces before is not among the items.
    pub not_carried: bool,
}

impl KeysAt {
    /// Whether every block read, the budget lasted, the index covers the piece to the place and the piece carries
    /// the keys in force at its start.
    pub fn is_whole(&self) -> bool {
        self.lost.is_empty() && self.uncovered.is_empty() && !self.spent && !self.not_carried
    }
}

/// A block of state records a lookup didn't take: it doesn't read, or its record isn't the one its entry names. The
/// slot may have a newer record than the one found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    /// Where the block starts in the piece.
    pub offset: u64,
    pub slot: Slot,
}

/// What a lookup of one record found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lookup {
    /// The record, None when no entry led to one.
    pub item: Option<StateItem>,
    /// The newer blocks of the slot that didn't read.
    pub lost: Vec<Lost>,
    /// Stretches of the piece between the record (the piece's start when none was found) and the place that the
    /// index doesn't cover, as offsets in the piece: a newer record may lie there.
    pub uncovered: Vec<Range<u64>>,
    /// The lookup's budget ([OpenOptions::state_read_max](super::OpenOptions::state_read_max)) ran out before it found a record that reads: older candidates were
    /// not read.
    pub spent: bool,
    /// A key lookup ([TapeReader::key_at], [TapeReader::state_at] of a [Slot::Keyed]) found no record, or only one the
    /// piece's carry holds, and the piece doesn't carry the keys in force at its start
    /// ([TrackStart::keys_carried]): the key's newest record may lie only in the pieces before.
    pub not_carried: bool,
}

impl Lookup {
    /// Whether nothing newer can hide: every block read, the budget lasted, the index covers the stretch to the
    /// place and, for a key, the piece carries the keys in force at its start or holds a record of it.
    pub fn is_whole(&self) -> bool {
        self.lost.is_empty() && self.uncovered.is_empty() && !self.spent && !self.not_carried
    }
}

/// Every definition in force at a place: each definition slot's newest record behind it, see
/// [TapeReader::definitions_at].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefinitionsAt {
    pub items: BTreeMap<Slot, StateItem>,
    /// Blocks that didn't read: the slots they held may keep an older definition, or none.
    pub lost: Vec<Lost>,
    /// Stretches of the piece before the place that the index doesn't cover, as offsets in the piece: a definition
    /// there is not among the items.
    pub uncovered: Vec<Range<u64>>,
    /// The lookup's budget ([OpenOptions::state_read_max](super::OpenOptions::state_read_max)) ran out: the slots not yet looked up are not among the items.
    pub spent: bool,
    /// The piece head's rows whose track has no definition among the items, under its number with its id and owner,
    /// that the piece doesn't carry: marked [TrackStart::not_carried], the cut that started the piece had no room for
    /// it; unmarked, in a piece after another, its carry holds no definition of the track (a crash tore the carry or
    /// came before it). Without the pieces before, the track is not defined. A row whose definition is among the items
    /// is not named.
    pub not_carried: Vec<TrackStart>,
}

impl DefinitionsAt {
    /// The definitions' items, by slot.
    pub fn items(&self) -> Vec<Vec<u8>> {
        self.items.values().map(|s| s.item.clone()).collect()
    }

    /// Whether every block read, the budget lasted and the index covers the piece to the place.
    pub fn is_whole(&self) -> bool {
        self.lost.is_empty() && self.uncovered.is_empty() && !self.spent
    }

    /// The number of the clock of key `key` and owner `owner` ([ClockDef::owner](crate::ClockDef::owner)) among the
    /// definitions.
    pub fn clock_number(&self, key: crate::ClockKey, owner: [u8; 32]) -> Option<crate::ClockNum> {
        self.items.iter().find_map(|(slot, s)| {
            let Slot::Clock { number } = slot else {
                return None;
            };
            matches!(
                crate::Describe::from_ww_bytes(&s.item),
                Ok(crate::Describe::Clock(c)) if c.key == key && c.owner == owner
            )
            .then_some(*number)
        })
    }

    /// The number of the track of id `id` ([TrackDef::id](crate::TrackDef::id)) and owner `owner` among the
    /// definitions: how a reader finds a track it knows by its key.
    pub fn track_number(&self, id: TrackId, owner: [u8; 32]) -> Option<crate::TrackNum> {
        let tracks = self.items.iter().filter_map(|(slot, s)| match slot {
            Slot::Track { number } => Some((*number, s)),
            _ => None,
        });
        for (number, s) in tracks {
            if matches!(
                crate::Describe::from_ww_bytes(&s.item),
                Ok(crate::Describe::Track(t)) if t.id() == id && t.owner == owner
            ) {
                return Some(number);
            }
        }
        None
    }
}

/// Whether `items` hold the definition of head row `row`'s track: under its number, with its id and owner. A number
/// reused by another track doesn't count.
fn defines(items: &BTreeMap<Slot, StateItem>, row: &TrackStart) -> bool {
    let Some(item) = items.get(&Slot::Track {
        number: row.track_number,
    }) else {
        return false;
    };
    matches!(
        crate::Describe::from_ww_bytes(&item.item),
        Ok(crate::Describe::Track(t)) if t.id() == row.track_id && t.owner == row.owner.0
    )
}

/// The state entries of a piece, in file order and sorted: by slot then offset, and by hash then offset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StateIndex {
    entries: Vec<(IndexEntry, StateEntry)>,
    by_slot: Vec<usize>,
    by_hash: Vec<usize>,
    /// The blocks of puts ([FLAG_REPEAT](crate::FLAG_REPEAT)) by offset: one entry of each
    puts: BTreeMap<u64, IndexEntry>,
}

impl StateIndex {
    pub(super) fn new(entries: Vec<(IndexEntry, StateEntry)>) -> Self {
        let mut by_slot: Vec<usize> = (0..entries.len()).collect();
        let mut by_hash = by_slot.clone();
        let key = |i: &usize| entries.get(*i).map(|(e, s)| (s.slot, e.offset));
        by_slot.sort_by_key(key);
        by_hash.sort_by_key(|i| entries.get(*i).map(|(e, s)| (s.hash, e.offset)));
        let puts = entries
            .iter()
            .filter(|(e, _)| e.repeat)
            .map(|(e, _)| (e.offset, *e))
            .collect();
        Self {
            entries,
            by_slot,
            by_hash,
            puts,
        }
    }

    /// The block of puts that ends at `at`.
    pub(super) fn puts_before(&self, at: u64) -> Option<&IndexEntry> {
        self.puts
            .range(..at)
            .next_back()
            .map(|(_, e)| e)
            .filter(|e| e.offset.saturating_add(u64::from(e.len)) == at)
    }

    /// The block of puts that starts at `at`.
    pub(super) fn puts_at(&self, at: u64) -> Option<&IndexEntry> {
        self.puts.get(&at)
    }

    fn at(&self, i: &usize) -> Option<&(IndexEntry, StateEntry)> {
        self.entries.get(*i)
    }

    /// The entries of `slot` whose block starts before `before`, oldest first.
    pub(super) fn of_slot(
        &self,
        slot: Slot,
        before: u64,
    ) -> impl DoubleEndedIterator<Item = &(IndexEntry, StateEntry)> {
        let key = |i: &usize| self.at(i).map(|(e, s)| (s.slot, e.offset));
        let lo = self.by_slot.partition_point(|i| key(i) < Some((slot, 0)));
        let hi = self
            .by_slot
            .partition_point(|i| key(i) < Some((slot, before)));
        self.by_slot
            .get(lo..hi.max(lo))
            .unwrap_or_default()
            .iter()
            .filter_map(|i| self.at(i))
    }

    /// The entries of item `hash`, oldest first.
    fn of_hash(
        &self,
        hash: ItemHash,
    ) -> impl DoubleEndedIterator<Item = &(IndexEntry, StateEntry)> {
        let key = |i: &usize| self.at(i).map(|(_, s)| s.hash);
        let lo = self.by_hash.partition_point(|i| key(i) < Some(hash));
        let hi = self.by_hash.partition_point(|i| key(i) <= Some(hash));
        self.by_hash
            .get(lo..hi.max(lo))
            .unwrap_or_default()
            .iter()
            .filter_map(|i| self.at(i))
    }

    /// The keyed slots of `track` whose key may start with `prefix` and that have an entry whose block starts before
    /// `before`, in key order, each once with its newest such entry and whether the index alone decides the prefix.
    fn key_slots(
        &self,
        track: TrackNum,
        prefix: &[u8],
        before: u64,
    ) -> Vec<(KeyId, &(IndexEntry, StateEntry), bool)> {
        let mut out: Vec<(KeyId, &(IndexEntry, StateEntry), bool)> = Vec::new();
        for (key, found, sure) in self.keyed(track, prefix) {
            if found.0.offset >= before {
                continue;
            }
            match out.last_mut() {
                // sorted by offset within a slot: a later one is newer
                Some(last) if last.0 == key => last.1 = found,
                _ => out.push((key, found, sure)),
            }
        }
        out
    }

    /// The entries of `track`'s keys that may start with `prefix`, in key order, those of a key in file order, each
    /// with whether the index alone decides the prefix.
    pub(super) fn keyed<'x, 'p>(
        &'x self,
        track: TrackNum,
        prefix: &'p [u8],
    ) -> impl Iterator<Item = (KeyId, &'x (IndexEntry, StateEntry), bool)> + use<'x, 'p> {
        let mut head = [0u8; crate::KEY_HEAD_LEN];
        for (d, s) in head.iter_mut().zip(prefix) {
            *d = *s;
        }
        let from = Slot::Keyed {
            track,
            key: KeyId {
                head,
                len: 0,
                hash: 0,
            },
        };
        let key = |i: &usize| self.at(i).map(|(_, s)| s.slot);
        let lo = self.by_slot.partition_point(|i| key(i) < Some(from));
        let n = prefix.len().min(crate::KEY_HEAD_LEN);
        self.by_slot
            .get(lo..)
            .unwrap_or_default()
            .iter()
            .filter_map(|i| self.at(i))
            .map_while(move |found| match found.1.slot {
                Slot::Keyed { track: t, key }
                    if t == track && key.head.get(..n) == prefix.get(..n) =>
                {
                    Some((key, found))
                }
                _ => None,
            })
            .filter_map(move |(key, found)| match key.has_prefix(prefix) {
                Some(true) => Some((key, found, true)),
                Some(false) => None,
                None => Some((key, found, false)),
            })
    }

    /// The entries in file order.
    pub(super) fn entries(&self) -> &[(IndexEntry, StateEntry)] {
        &self.entries
    }

    /// The definition slots with an entry whose block starts before `before`.
    #[cfg(test)]
    fn definition_slots(&self, before: u64) -> Vec<Slot> {
        self.slots(before, Slot::is_definition)
    }

    /// The slots `of` takes with a record whose block starts before `before`, each once, in slot order.
    fn slots(&self, before: u64, of: impl Fn(&Slot) -> bool) -> Vec<Slot> {
        let mut out: Vec<Slot> = Vec::new();
        for (e, s) in self.by_slot.iter().filter_map(|i| self.at(i)) {
            if of(&s.slot) && e.offset < before && out.last() != Some(&s.slot) {
                out.push(s.slot);
            }
        }
        out
    }
}

/// The records of a block a lookup keeps: those it may return, as (slot, hash, time, item).
type Kept = Vec<(Slot, ItemHash, Option<ClockTime>, Vec<u8>)>;

/// What a lookup made of a block.
#[derive(Debug, PartialEq, Eq)]
enum Read {
    /// The block read: its header flags, the records the lookup keeps of it
    Kept { flags: u16, records: Kept },
    /// It didn't read, or isn't the block its entry names
    Bad,
    /// The budget has no room for it
    Spent,
}

/// What a lookup taking an entry found.
enum Taken {
    Item(StateItem),
    Lost,
    Spent,
}

/// The records a lookup may return.
#[derive(Copy, Clone, Debug)]
enum Wanted<'w> {
    /// These, by slot and hash
    Items(&'w BTreeSet<(Slot, ItemHash)>),
    /// Every record of one slot
    Slot(Slot),
}

impl Wanted<'_> {
    fn takes(&self, slot: Slot, hash: ItemHash) -> bool {
        match self {
            Self::Items(items) => items.contains(&(slot, hash)),
            Self::Slot(s) => *s == slot,
        }
    }
}

/// What a lookup read: what it made of each block by offset.
struct Reads<'w> {
    blocks: BTreeMap<u64, Read>,
    /// The records the lookup may return
    wanted: Wanted<'w>,
    /// What it may still spend
    left: u64,
    /// Every state entry of the piece, sorted once a block of a group of puts asks for its group's blocks
    all: Option<Arc<StateIndex>>,
    /// The groups of puts walked: each once, however many of its records the lookup takes
    groups: Groups,
}

impl<'w> Reads<'w> {
    fn new(wanted: Wanted<'w>, left: u64) -> Self {
        Self {
            blocks: BTreeMap::new(),
            wanted,
            left,
            all: None,
            groups: Groups::default(),
        }
    }

    /// Start another lookup with `left` to spend: the blocks read stay, and cost it nothing. One the budget had no room
    /// for is asked for again.
    fn renew(&mut self, left: u64) {
        self.left = left;
        self.blocks.retain(|_, read| *read != Read::Spent);
    }

    /// Spend `n` bytes; false when they don't fit what is left.
    fn spend(&mut self, n: u64) -> bool {
        match self.left.checked_sub(n) {
            Some(left) => {
                self.left = left;
                true
            }
            None => false,
        }
    }
}

impl<S: ByteSource> TapeReader<S> {
    /// The index entries of piece `i`'s state records, in file order.
    pub fn state_entries(&self, i: usize) -> R<Vec<(IndexEntry, StateEntry)>, S> {
        Ok(self.state_index(i, Scope::All)?.entries.clone())
    }

    /// Piece `i`'s state entries of `scope` sorted: from the reader's cache, or read from their lists, sorted and put
    /// there.
    pub(super) fn state_index(&self, i: usize, scope: Scope) -> R<Arc<StateIndex>, S> {
        let p = self.piece(i)?;
        if let Some(ix) = self.states.get(p.start, scope) {
            return Ok(ix);
        }
        let listed = match scope {
            Scope::All => self.track_entries(i, STATE_TRACK_ID)?,
            Scope::Definitions => self.entries_of(p, Lists::State(0))?,
            Scope::Track(t) => self.entries_of(p, Lists::State(t.get()))?,
        };
        let entries: Vec<(IndexEntry, StateEntry)> = listed
            .into_iter()
            .filter_map(|e| Some((e, e.state()?)))
            .collect();
        Ok(self.states.put(p.start, scope, StateIndex::new(entries)))
    }

    /// The state entries of piece `i` that state track `track` holds, keyed or not, whose ticks lie in `ticks`, in
    /// file order. Only the pages of the track's puts whose rows reach `ticks` are read ([Self::state_pages]).
    pub fn state_entries_in(
        &self,
        i: usize,
        track: TrackNum,
        ticks: RangeInclusive<i64>,
    ) -> R<Vec<(IndexEntry, StateEntry)>, S> {
        let (from, to) = (*ticks.start(), *ticks.end());
        let mut out = Vec::new();
        for page in self.state_pages(i, track)? {
            if page.row.reaches_ticks(from, to) {
                out.extend(self.page_entries(i, &page)?);
            }
        }
        let p = self.piece(i)?;
        Ok(in_order(p, out)?
            .into_iter()
            .filter_map(|e| Some((e, e.state()?)))
            .filter(|(_, s)| ticks.contains(&s.ticks))
            .collect())
    }

    /// The record of `slot` in force at tick `tick` in piece `i`: of the slot's records, the one of the largest tick
    /// at most `tick`, of those the last in the file; an older one where that block doesn't read. A record of track
    /// 0 is at tick 0.
    ///
    /// It answers for this piece alone. In a piece after another, a record at a tick before the piece's first own put may
    /// have been in force only in the pieces before, and [Lookup::is_whole] doesn't tell so:
    /// [ChainPieces::keys_at_tick](super::ChainPieces::keys_at_tick) does, for a keyed track.
    ///
    /// Only pages whose rows reach `tick` are read ([Self::state_pages], [Self::definition_pages]), the newest
    /// first, until no page left can hold a newer record. Its `uncovered` stretches are those of the whole piece: a
    /// record there may be newer by tick wherever it lies.
    pub fn state_at_tick(&self, i: usize, slot: Slot, tick: i64) -> R<Lookup, S> {
        let pages = match Scope::of(slot) {
            Scope::Track(t) => self.state_pages(i, t)?,
            _ => self.definition_pages(i)?,
        };
        // the pages that may hold a record at or before the tick, by the newest tick they may hold
        let newest = |p: &IndexPage| p.row.last_tick.min(tick);
        let mut pages: Vec<IndexPage> = pages
            .into_iter()
            .filter(|p| p.row.first_tick <= tick)
            .collect();
        pages.sort_by_key(|p| core::cmp::Reverse(newest(p)));
        let mut pages = pages.into_iter().peekable();
        let mut candidates: Vec<(IndexEntry, StateEntry)> = Vec::new();
        let mut reads = Reads::new(Wanted::Slot(slot), self.state_read_max);
        let mut found = Lookup::default();
        loop {
            // read the pages until none left can hold a record newer than the newest candidate
            while let Some(page) = pages.next_if(|p| {
                candidates
                    .iter()
                    .map(|(_, s)| s.ticks)
                    .max()
                    .is_none_or(|c| newest(p) >= c)
            }) {
                let entries = self.page_entries(i, &page)?;
                candidates.extend(
                    entries
                        .into_iter()
                        .filter_map(|e| Some((e, e.state()?)))
                        .filter(|(_, s)| s.slot == slot && s.ticks <= tick),
                );
            }
            let Some(best) = candidates
                .iter()
                .enumerate()
                .max_by_key(|(_, (e, s))| (s.ticks, e.offset))
                .map(|(k, _)| k)
            else {
                break;
            };
            let (e, s) = candidates.swap_remove(best);
            match self.take(i, &e, &s, &mut reads)? {
                Taken::Item(item) => {
                    found.item = Some(item);
                    break;
                }
                Taken::Lost => found.lost.push(Lost {
                    offset: e.offset,
                    slot,
                }),
                Taken::Spent => {
                    found.spent = true;
                    break;
                }
            }
        }
        found.uncovered = self.uncovered(self.piece(i)?, 0..u64::MAX)?;
        if let Slot::Keyed { track, .. } = slot {
            found.not_carried = self.key_not_carried(i, track, &found)?;
        }
        Ok(found)
    }

    /// The record of `slot` in force at `offset` in piece `i`: the newest one whose block starts before `offset`.
    pub fn state_at(&self, i: usize, slot: Slot, offset: u64) -> R<Lookup, S> {
        let ix = self.state_index(i, Scope::of(slot))?;
        let candidates: Vec<&(IndexEntry, StateEntry)> = ix.of_slot(slot, offset).rev().collect();
        let mut found = self.first_good(i, &candidates)?;
        let from = found.item.as_ref().map_or(0, |s| s.offset);
        found.uncovered = self.uncovered(self.piece(i)?, from..offset)?;
        if let Slot::Keyed { track, .. } = slot {
            found.not_carried = self.key_not_carried(i, track, &found)?;
        }
        Ok(found)
    }

    /// The hash of the record of `slot` in force at `offset` in piece `i`, from the index alone: the newest one whose
    /// block starts before `offset`.
    pub(super) fn hash_at(&self, i: usize, slot: Slot, offset: u64) -> R<Option<ItemHash>, S> {
        let ix = self.state_index(i, Scope::of(slot))?;
        Ok(ix.of_slot(slot, offset).next_back().map(|(_, s)| s.hash))
    }

    /// The newest record of piece `i` whose item hashes to `hash`, of any slot. Its `uncovered` stretches run from
    /// the record to the piece's end.
    pub fn item_by_hash(&self, i: usize, hash: ItemHash) -> R<Lookup, S> {
        let ix = self.state_index(i, Scope::All)?;
        let candidates: Vec<&(IndexEntry, StateEntry)> = ix.of_hash(hash).rev().collect();
        let mut found = self.first_good(i, &candidates)?;
        let from = found.item.as_ref().map_or(0, |s| s.offset);
        found.uncovered = self.uncovered(self.piece(i)?, from..u64::MAX)?;
        Ok(found)
    }

    /// Every definition in force at `offset` in piece `i` (`u64::MAX`: at its end): each definition slot's newest
    /// record whose block starts before `offset`, an older one where that block doesn't read.
    ///
    /// A piece whose producer states a newer major wire line than this reader reads is refused
    /// ([ReadError::WireLine]): no definition of it is handed over to be decoded.
    pub fn definitions_at(&self, i: usize, offset: u64) -> R<DefinitionsAt, S> {
        self.definitions_of(i, offset, Slot::is_definition)
    }

    /// Whether the entries a lookup gave of piece `i` may lack a block that starts before `before`: its index doesn't
    /// cover a stretch there and no scan reached it. The newest record of a value found may then be an older one.
    pub(crate) fn misses_blocks(&self, i: usize, before: u64) -> R<bool, S> {
        Ok(!self.uncovered(self.piece(i)?, 0..before)?.is_empty())
    }

    /// The index entries of the definitions of piece `i`, in file order, from the index alone.
    pub(crate) fn definition_entries(&self, i: usize) -> R<Vec<IndexEntry>, S> {
        self.entries_of(self.piece(i)?, Lists::State(0))
    }

    /// [Self::definitions_at] of only the definition slots `of` takes, and the producer's, whose wire line it checks:
    /// a lookup that reads no other block.
    pub(crate) fn definitions_of(
        &self,
        i: usize,
        offset: u64,
        of: impl Fn(&Slot) -> bool,
    ) -> R<DefinitionsAt, S> {
        let ix = self.state_index(i, Scope::Definitions)?;
        let slots = ix.slots(offset, |s| {
            s.is_definition() && (of(s) || *s == Slot::Producer)
        });
        let wanted: BTreeSet<(Slot, ItemHash)> = slots
            .iter()
            .flat_map(|slot| ix.of_slot(*slot, offset).map(|(_, s)| (s.slot, s.hash)))
            .collect();
        let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
        let mut out = DefinitionsAt::default();
        'slots: for slot in slots {
            for (e, s) in ix.of_slot(slot, offset).rev() {
                match self.take(i, e, s, &mut reads)? {
                    Taken::Item(item) => {
                        out.items.insert(slot, item);
                        break;
                    }
                    Taken::Lost => out.lost.push(Lost {
                        offset: e.offset,
                        slot,
                    }),
                    Taken::Spent => {
                        out.spent = true;
                        break 'slots;
                    }
                }
            }
        }
        if let Some(p) = out.items.get(&Slot::Producer) {
            if let Ok(crate::Describe::Producer(p)) = crate::Describe::from_ww_bytes(&p.item)
                && let Err(error) = p.check_line()
            {
                return Err(ReadError::WireLine {
                    piece: i,
                    error: alloc::boxed::Box::new(error),
                });
            }
            if !of(&Slot::Producer) {
                out.items.remove(&Slot::Producer);
            }
        }
        let piece = self.piece(i)?;
        out.uncovered = self.uncovered(piece, 0..offset)?;
        let head = self.head_of(piece)?;
        let (after_another, rows) = head.head.as_ref().map_or((false, &[][..]), |(h, rows)| {
            (h.prev.is_some(), rows.as_slice())
        });
        for r in rows {
            if defines(&out.items, r) {
                continue;
            }
            let slot = Slot::Track {
                number: r.track_number,
            };
            // an unmarked row's definition the carry was to hold: missing when a crash tore the carry
            if r.not_carried || (after_another && of(&slot) && !self.carry_defines(i, &ix, slot)?) {
                out.not_carried.push(*r);
            }
        }
        Ok(out)
    }

    /// The newest record of every plain state track with a record in piece `i` before `before`, by track number: what
    /// a chain resumed after the piece goes on from. None for a track whose newest record doesn't read, is past
    /// the budget, or may lie in a stretch the index doesn't cover: an older one isn't in force.
    pub(crate) fn states_in(
        &self,
        i: usize,
        before: u64,
    ) -> R<Vec<(TrackNum, Option<StateItem>)>, S> {
        let ix = self.state_index(i, Scope::All)?;
        let piece = self.piece(i)?;
        let slots = ix.slots(before, |s| matches!(s, Slot::State { .. }));
        // a carried block holds the records of many tracks: those whose newest lies in one block are looked up together
        let mut by_block: BTreeMap<u64, Vec<(TrackNum, Slot)>> = BTreeMap::new();
        for slot in slots {
            if let (Slot::State { track }, Some((e, _))) =
                (slot, ix.of_slot(slot, before).next_back())
            {
                by_block.entry(e.offset).or_default().push((track, slot));
            }
        }
        let mut out = BTreeMap::new();
        for slots in by_block.into_values() {
            let wanted: BTreeSet<(Slot, ItemHash)> = slots
                .iter()
                .flat_map(|(_, slot)| ix.of_slot(*slot, before).map(|(_, s)| (s.slot, s.hash)))
                .collect();
            let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
            for (track, slot) in slots {
                reads.renew(self.state_read_max);
                let candidates = ix.of_slot(slot, before).rev();
                let mut found = self.first_read(i, candidates, &mut reads)?;
                if found.spent {
                    // the other tracks' records took of the budget: the track's alone may fit it
                    let alone: Vec<_> = ix.of_slot(slot, before).rev().collect();
                    found = self.first_good(i, &alone)?;
                }
                // a newer record may lie in a stretch no index covers
                let known = match &found.item {
                    Some(s) if found.lost.is_empty() => {
                        self.uncovered(piece, s.offset..before)?.is_empty()
                    }
                    _ => false,
                };
                out.insert(track, found.item.filter(|_| known));
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The keyed state tracks with records in piece `i`, from the index alone.
    pub(crate) fn keyed_tracks_in(&self, i: usize) -> R<BTreeSet<TrackNum>, S> {
        let ix = self.state_index(i, Scope::All)?;
        Ok(ix
            .slots(u64::MAX, |s| matches!(s, Slot::Keyed { .. }))
            .into_iter()
            .filter_map(|s| match s {
                Slot::Keyed { track, .. } => Some(track),
                _ => None,
            })
            .collect())
    }

    /// The index entries of key `key`'s records on keyed state track `track` in piece `i`, oldest first, from the
    /// index alone. Another key of the same [KeyId] would share them; the records decide ([Self::key_at]).
    pub fn key_entries(
        &self,
        i: usize,
        track: TrackNum,
        key: &[u8],
    ) -> R<Vec<(IndexEntry, StateEntry)>, S> {
        let Some(key) = KeyId::of(key) else {
            return Ok(Vec::new());
        };
        let ix = self.state_index(i, Scope::Track(track))?;
        Ok(ix
            .of_slot(Slot::Keyed { track, key }, u64::MAX)
            .copied()
            .collect())
    }

    /// The record of key `key` on keyed state track `track` in force at `offset` in piece `i`: the newest one whose
    /// block starts before `offset`, a value or a deletion ([StateItem::keyed]).
    pub fn key_at(&self, i: usize, track: TrackNum, key: &[u8], offset: u64) -> R<Lookup, S> {
        let mut found = Lookup::default();
        if let Some(id) = KeyId::of(key) {
            let ix = self.state_index(i, Scope::Track(track))?;
            let slot = Slot::Keyed { track, key: id };
            let candidates: Vec<&(IndexEntry, StateEntry)> =
                ix.of_slot(slot, offset).rev().collect();
            let wanted = candidates.iter().map(|(_, s)| (s.slot, s.hash)).collect();
            let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
            for (e, s) in candidates {
                match self.take(i, e, s, &mut reads)? {
                    Taken::Item(item) if is_key(&item, key) => {
                        found.item = Some(item);
                        break;
                    }
                    Taken::Item(_) => {}
                    Taken::Lost => found.lost.push(Lost {
                        offset: e.offset,
                        slot: s.slot,
                    }),
                    Taken::Spent => {
                        found.spent = true;
                        break;
                    }
                }
            }
        }
        let from = found.item.as_ref().map_or(0, |s| s.offset);
        found.uncovered = self.uncovered(self.piece(i)?, from..offset)?;
        found.not_carried = self.key_not_carried(i, track, &found)?;
        Ok(found)
    }

    /// Every record of key `key` on keyed state track `track` in piece `i` whose block starts before `before`,
    /// newest first: its history, values and deletions.
    pub fn key_history(&self, i: usize, track: TrackNum, key: &[u8], before: u64) -> R<History, S> {
        let mut out = History::default();
        if let Some(id) = KeyId::of(key) {
            let ix = self.state_index(i, Scope::Track(track))?;
            let slot = Slot::Keyed { track, key: id };
            let candidates: Vec<&(IndexEntry, StateEntry)> =
                ix.of_slot(slot, before).rev().collect();
            let wanted = candidates.iter().map(|(_, s)| (s.slot, s.hash)).collect();
            let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
            for (e, s) in candidates {
                match self.take(i, e, s, &mut reads)? {
                    Taken::Item(item) if is_key(&item, key) => out.items.push(item),
                    Taken::Item(_) => {}
                    Taken::Lost => out.lost.push(Lost {
                        offset: e.offset,
                        slot: s.slot,
                    }),
                    Taken::Spent => {
                        out.spent = true;
                        break;
                    }
                }
            }
        }
        out.uncovered = self.uncovered(self.piece(i)?, 0..before)?;
        Ok(out)
    }

    /// The live keys of keyed state track `track` in piece `i` that may start with `prefix`, as of `offset`, from
    /// the index alone, in key order: each key whose newest record before `offset` is not a deletion. Exact for a
    /// prefix of at most [KEY_HEAD_LEN](crate::KEY_HEAD_LEN) bytes; past that [KeySlot::sure] says which only the
    /// record decides. Keys of one [KeyId] are one slot. A deletion is the index's mark, which no record checks
    /// here; [Self::keys_at] reads the records.
    ///
    /// The slots say nothing of what they may miss: keys the piece doesn't carry from the pieces before, records in
    /// blocks that don't read or in bytes the index doesn't cover. A caller that needs the set whole asks
    /// [Self::keys_at] ([KeysAt::is_whole]).
    pub fn key_slots(
        &self,
        i: usize,
        track: TrackNum,
        prefix: &[u8],
        offset: u64,
    ) -> R<Vec<KeySlot>, S> {
        let ix = self.state_index(i, Scope::Track(track))?;
        Ok(ix
            .key_slots(track, prefix, offset)
            .into_iter()
            .filter(|(_, (_, s), _)| !s.deleted)
            .map(|(key, (entry, _), sure)| KeySlot {
                key,
                entry: *entry,
                sure,
            })
            .collect())
    }

    /// The value of every key of keyed state track `track` in piece `i` that starts with `prefix`, in force at
    /// `offset`: each key's newest record whose block starts before `offset`, an older one where that block doesn't
    /// read. Keys whose newest record read is a deletion are left out: the record decides, not the index's
    /// deletion mark. Of two keys of one [KeyId], only the one written last is listed ([state](crate::state)).
    pub fn keys_at(&self, i: usize, track: TrackNum, prefix: &[u8], offset: u64) -> R<KeysAt, S> {
        Ok(self.keys_with_deletions(i, track, prefix, offset)?.0)
    }

    /// [Self::keys_at], and the records of the keys whose newest record read is a deletion: what a resume takes
    /// over the keys of the pieces before.
    pub(crate) fn keys_with_deletions(
        &self,
        i: usize,
        track: TrackNum,
        prefix: &[u8],
        offset: u64,
    ) -> R<(KeysAt, Vec<StateItem>), S> {
        let ix = self.state_index(i, Scope::Track(track))?;
        // the index's deletion mark is not taken: the record read decides whether the key lives
        let slots: Vec<Slot> = ix
            .key_slots(track, prefix, offset)
            .into_iter()
            .map(|(_, (_, s), _)| s.slot)
            .collect();
        let wanted: BTreeSet<(Slot, ItemHash)> = slots
            .iter()
            .flat_map(|slot| ix.of_slot(*slot, offset).map(|(_, s)| (s.slot, s.hash)))
            .collect();
        let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
        let mut out = KeysAt::default();
        let mut deleted = Vec::new();
        'slots: for slot in slots {
            for (e, s) in ix.of_slot(slot, offset).rev() {
                match self.take(i, e, s, &mut reads)? {
                    Taken::Item(item) => {
                        if let Some(k) = item.keyed()
                            && k.key.starts_with(prefix)
                        {
                            if k.value.is_some() {
                                out.items.insert(k.key.to_vec(), item);
                            } else {
                                deleted.push(item);
                            }
                        }
                        break;
                    }
                    Taken::Lost => out.lost.push(Lost {
                        offset: e.offset,
                        slot,
                    }),
                    Taken::Spent => {
                        out.spent = true;
                        break 'slots;
                    }
                }
            }
        }
        out.uncovered = self.uncovered(self.piece(i)?, 0..offset)?;
        out.not_carried = self.keys_not_carried(i, track)?;
        Ok((out, deleted))
    }

    /// Whether the key lookup `found` in piece `i` may miss a newer record in the pieces before: the piece doesn't
    /// carry the keys of `track` in force at its start, and it found no record or only one the piece's carry holds,
    /// which may be stale.
    fn key_not_carried(&self, i: usize, track: TrackNum, found: &Lookup) -> R<bool, S> {
        if !self.keys_not_carried(i, track)? {
            return Ok(false);
        }
        match &found.item {
            None => Ok(true),
            Some(item) => self.in_carry(i, item.offset),
        }
    }

    /// Whether the block at `offset` in piece `i` lies in the blocks after the piece head that all belong with the
    /// next ([FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT)), the carry a cut puts before the first call's own block. A block
    /// on the way that doesn't read counts the record as carried. The walk reads the blocks before `offset` alone.
    fn in_carry(&self, i: usize, offset: u64) -> R<bool, S> {
        Ok(offset < self.carry_end(i, offset)?)
    }

    /// Where the carry of piece `i` ([Self::in_carry]) ends, as an offset in the piece: its first block past the head
    /// that no cut writes there, or the piece's end. A carry is blocks of puts marked
    /// [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT), none of a group ([FLAG_GROUP](crate::FLAG_GROUP)): the blocks of the
    /// first call's group are marked with next too, and hold newer records. Puts of the first call that aren't in a
    /// group look like carried ones and count as such, so a record in the carry may be the piece's own. 0 when the piece doesn't start with its
    /// head, `u64::MAX` past a block on the way that doesn't read. The walk stops past `limit`.
    pub(crate) fn carry_end(&self, i: usize, limit: u64) -> R<u64, S> {
        self.head_run_end(i, limit, |b| {
            b.kind.holds_records()
                && b.flags & (crate::FLAG_WITH_NEXT | crate::FLAG_GROUP) == crate::FLAG_WITH_NEXT
        })
    }

    /// Whether piece `i`, unclosed, holds nothing a resume keeps but its head: every block after it belongs with a next
    /// one that isn't there or doesn't read, its carry among them, or is of a close a crash tore.
    pub(crate) fn is_head_alone(&self, i: usize) -> R<bool, S> {
        let p = self.piece(i)?;
        let end = self.head_run_end(i, u64::MAX, |b| {
            b.flags & crate::FLAG_WITH_NEXT != 0 || crate::index::is_structural(b.kind)
        })?;
        Ok(end >= p.end.saturating_sub(p.start))
    }

    /// The tracks of piece `i`'s head rows whose definition its carry was to hold and doesn't: a crash took the carry,
    /// or a writer up to 0.35.0 closed the piece without it. Rows marked [TrackStart::not_carried] are passed over, and
    /// none is given of a chain's first piece or of a head that doesn't read.
    pub(crate) fn tracks_not_carried(&self, i: usize) -> R<Vec<TrackNum>, S> {
        let head = self.head_of(self.piece(i)?)?;
        let Some((_, rows)) = head.head.as_ref().filter(|(h, _)| h.prev.is_some()) else {
            return Ok(Vec::new());
        };
        let ix = self.state_index(i, Scope::Definitions)?;
        let mut lacking = Vec::new();
        for r in rows.iter().filter(|r| !r.not_carried) {
            let number = r.track_number;
            if !self.carry_defines(i, &ix, Slot::Track { number })? {
                lacking.push(number);
            }
        }
        Ok(lacking)
    }

    /// Where the blocks right after piece `i`'s head that `run` takes end, see [Self::carry_end].
    fn head_run_end(&self, i: usize, limit: u64, run: impl Fn(&Block<'_>) -> bool) -> R<u64, S> {
        let p = self.piece(i)?;
        let target = p.start.saturating_add(limit);
        let mut at = p.start;
        let mut head = true;
        while at <= target && at < p.end {
            let Ok((b, end)) = self.good_block(at, p.end)? else {
                return Ok(u64::MAX);
            };
            let b = b.block();
            if head {
                if b.kind != crate::BlockKind::PieceHead {
                    return Ok(0);
                }
                head = false;
            } else if !run(&b) {
                break;
            }
            at = end;
        }
        Ok(at.saturating_sub(p.start))
    }

    /// Whether piece `i` may lack the keys of keyed state track `track` in force at its start: its head doesn't read,
    /// or it follows another piece and its head's row of the track isn't marked [TrackStart::keys_carried]. A track
    /// without a row has no records before the piece, unless the head says the pieces before met bytes their writer
    /// couldn't read ([PieceHead::unlisted_keys_unknown](crate::piece::PieceHead::unlisted_keys_unknown)).
    pub(super) fn keys_not_carried(&self, i: usize, track: TrackNum) -> R<bool, S> {
        let piece = self.piece(i)?;
        let head = self.head_of(piece)?;
        if head.error.is_some() {
            return Ok(true);
        }
        let Some((head, rows)) = &head.head else {
            // a chain's first piece, or a tape begun without a head: nothing comes before
            let ident = piece.close.as_ref().and_then(|(c, _)| c.ident);
            let first = ident.is_some_and(|d| d.seq == 0);
            return Ok(!first && !self.is_headless(piece)?);
        };
        if head.prev.is_none() {
            return Ok(false);
        }
        let Some(row) = rows.iter().find(|r| r.track_number == track) else {
            return Ok(head.unlisted_keys_unknown);
        };
        if !row.keys_carried {
            return Ok(true);
        }
        // the mark holds only with the carry it promises: torn by a crash, or never written, the keys aren't there
        let ix = self.state_index(i, Scope::Definitions)?;
        Ok(!self.carry_defines(i, &ix, Slot::Track { number: track })?)
    }

    /// Whether piece `p`, whose head didn't read, was begun without one: it starts with another good block.
    pub(super) fn is_headless(&self, p: &PieceInfo) -> R<bool, S> {
        let first = self.good_block(p.start, p.end)?;
        Ok(first.is_ok_and(|(b, _)| b.block().kind != crate::BlockKind::PieceHead))
    }

    /// Whether the carry of piece `i` ([Self::in_carry]) holds a record of definition slot `slot`: the oldest
    /// record of the slot in the piece's index lies in it. A cut writes a definition of each track its head carries
    /// there; a carry a crash tore, or one never written, holds none, and a scan lists no block of a torn run.
    fn carry_defines(&self, i: usize, ix: &StateIndex, slot: Slot) -> R<bool, S> {
        match ix.of_slot(slot, u64::MAX).next() {
            Some((e, _)) => self.in_carry(i, e.offset),
            None => Ok(false),
        }
    }

    /// The first of `candidates` (newest first) whose record reads and is the one its entry names.
    pub(super) fn first_good(
        &self,
        i: usize,
        candidates: &[&(IndexEntry, StateEntry)],
    ) -> R<Lookup, S> {
        let wanted: BTreeSet<(Slot, ItemHash)> =
            candidates.iter().map(|(_, s)| (s.slot, s.hash)).collect();
        let mut reads = Reads::new(Wanted::Items(&wanted), self.state_read_max);
        self.first_read(i, candidates.iter().copied(), &mut reads)
    }

    /// [Self::first_good] of `candidates` with the blocks `reads` holds, which wants the records of each.
    fn first_read<'e>(
        &self,
        i: usize,
        candidates: impl Iterator<Item = &'e (IndexEntry, StateEntry)>,
        reads: &mut Reads<'_>,
    ) -> R<Lookup, S> {
        let mut found = Lookup::default();
        for (e, s) in candidates {
            match self.take(i, e, s, reads)? {
                Taken::Item(item) => {
                    found.item = Some(item);
                    break;
                }
                Taken::Lost => found.lost.push(Lost {
                    offset: e.offset,
                    slot: s.slot,
                }),
                Taken::Spent => {
                    found.spent = true;
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The record entry `e` (listing `s`) names, its block read once into `reads`: the first of the block's records
    /// of the entry's slot and hash. Lost when the block doesn't read or holds no such record, and when a block of
    /// its group doesn't ([Self::group_reads]).
    fn take(&self, i: usize, e: &IndexEntry, s: &StateEntry, reads: &mut Reads<'_>) -> R<Taken, S> {
        let kept = match self.read_once(i, e, reads)? {
            Read::Kept { records, .. } => records,
            Read::Spent => return Ok(Taken::Spent),
            Read::Bad => return Ok(Taken::Lost),
        };
        let Some((_, _, at, item)) = kept
            .iter()
            .find(|(slot, hash, ..)| *hash == s.hash && *slot == s.slot)
        else {
            return Ok(Taken::Lost);
        };
        let item = StateItem {
            slot: s.slot,
            hash: s.hash,
            offset: e.offset,
            at: *at,
            item: item.clone(),
        };
        Ok(match self.group_reads(i, e, reads)? {
            Group::Whole => Taken::Item(item),
            Group::Spent => Taken::Spent,
            Group::Bad => Taken::Lost,
        })
    }

    /// What `reads` made of the block entry `e` names in piece `i`, read now when it hasn't been.
    fn read_once<'r>(&self, i: usize, e: &IndexEntry, reads: &'r mut Reads<'_>) -> R<&'r Read, S> {
        if !reads.blocks.contains_key(&e.offset) {
            let read = self.kept_of(i, e, reads)?;
            reads.blocks.insert(e.offset, read);
        }
        Ok(reads.blocks.get(&e.offset).unwrap_or(&Read::Bad))
    }

    /// Whether every block of the group of puts ([FLAG_GROUP](crate::FLAG_GROUP)) the block entry `e` names belongs
    /// to reads, each read once into `reads` and walked once ([super::group_walk]). A block of no group stands alone.
    ///
    /// A block of puts that doesn't read hides its marks, so before a block of a group without a start it may be of
    /// the group: Bad, as a scan drops such blocks after damage. The group's blocks are found among every state entry
    /// of the piece, sorted once per lookup that meets a group: a group's blocks may hold puts to any state track.
    fn group_reads(&self, i: usize, e: &IndexEntry, reads: &mut Reads<'_>) -> R<Group, S> {
        let from = match self.seen(i, e, reads)? {
            Seen::Spent => return Ok(Group::Spent),
            Seen::Marks(m) if m.group => At::new(e, m),
            Seen::Marks(_) | Seen::Bad => return Ok(Group::Whole),
        };
        let ix = if let Some(all) = &reads.all {
            Arc::clone(all)
        } else {
            let all = self.state_index(i, Scope::All)?;
            reads.all = Some(Arc::clone(&all));
            all
        };
        let mut groups = core::mem::take(&mut reads.groups);
        let read = groups.read(&ix, from, |e| self.seen(i, e, reads));
        reads.groups = groups;
        read
    }

    /// The marks of the block entry `e` names in piece `i`, read once into `reads`.
    fn seen(&self, i: usize, e: &IndexEntry, reads: &mut Reads<'_>) -> R<Seen, S> {
        Ok(match self.read_once(i, e, reads)? {
            Read::Kept { flags, .. } => Seen::Marks(Marks::of(*flags)),
            Read::Bad => Seen::Bad,
            Read::Spent => Seen::Spent,
        })
    }

    /// The records of the record block `e` names in piece `i` that `reads` wants, the bytes read, decoded and kept
    /// spent from its budget. A source that fails is an error.
    fn kept_of(&self, i: usize, e: &IndexEntry, reads: &mut Reads<'_>) -> R<Read, S> {
        if !reads.spend(u64::from(e.len)) {
            return Ok(Read::Spent);
        }
        let mut buf = Vec::new();
        let block = match self.read_block(i, e, &mut buf) {
            Ok(b) => b,
            Err(ReadError::Source(err)) => return Err(ReadError::Source(err)),
            Err(_) => return Ok(Read::Bad),
        };
        Ok(kept(&block, e, reads))
    }
}

/// The records of `block` that `reads` wants, read where `e` says. A coded body's decoded length, from the body's
/// head, is spent before it is decoded.
fn kept(block: &Block<'_>, e: &IndexEntry, reads: &mut Reads<'_>) -> Read {
    if block.kind != e.kind || wide(block.len()) != u64::from(e.len) {
        return Read::Bad;
    }
    if let Some(len) = block.decoded_len()
        && !reads.spend(wide(len))
    {
        return Read::Spent;
    }
    let mut buf = Vec::new();
    let Ok(b) = block.decode(&mut buf) else {
        return Read::Bad;
    };
    let keyed = b.is_keyed();
    let mut out = Vec::new();
    for r in b.records() {
        let Ok(r) = r else {
            return Read::Bad;
        };
        let Some(slot) = Slot::of(r.track, r.item, keyed) else {
            continue;
        };
        let hash = ItemHash::of(r.item);
        if reads.wanted.takes(slot, hash) {
            if !reads.spend(wide(r.item.len())) {
                return Read::Spent;
            }
            out.push((slot, hash, r.at, r.item.to_vec()));
        }
    }
    Read::Kept {
        flags: block.flags,
        records: out,
    }
}

/// Whether `item` is a record of key `key`.
fn is_key(item: &StateItem, key: &[u8]) -> bool {
    item.keyed().is_some_and(|k| k.key == key)
}

/// The stretches of `stretch` (offsets in piece `p`) that `p`'s index doesn't cover: the gaps a scan read past, those a
/// damaged index left, those its writer couldn't read, what lies past a cut, and a place past the piece's end
/// (`u64::MAX` stands for its end).
pub(super) fn uncovered(p: &PieceInfo, stretch: Range<u64>) -> Vec<Range<u64>> {
    let mut out: Vec<Range<u64>> = p
        .gaps
        .iter()
        .chain(p.index_gaps())
        .chain(p.unlisted())
        .map(|(at, len)| {
            let from = at.saturating_sub(p.start);
            from..from.saturating_add(*len)
        })
        .collect();
    if let Some(cut) = p.cut {
        out.push(cut.saturating_sub(p.start)..u64::MAX);
    }
    if stretch.end != u64::MAX {
        out.push(p.end.saturating_sub(p.start)..u64::MAX);
    }
    out.into_iter()
        .filter_map(|r| {
            let from = r.start.max(stretch.start);
            let to = r.end.min(stretch.end);
            (from < to).then_some(from..to)
        })
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::body::code_body;
    use crate::open::{RecordRef, write_records};
    use crate::reader::Found;
    use crate::{BlockId, BodyCodec, SessionTag};
    use crate::{ClockNum, RecordTrack, TrackNum};

    /// An lz4-coded block of `n` state records on track 5, `len` bytes each, the `i`th all `i`.
    fn coded(n: u8, len: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
        let items: Vec<Vec<u8>> = (0..n).map(|i| alloc::vec![i; len]).collect();
        let records: Vec<RecordRef<'_>> = items
            .iter()
            .enumerate()
            .map(|(i, item)| RecordRef {
                track: RecordTrack::from_u32(5),
                at: Some(ClockTime::new(ClockNum::new(1), i64::try_from(i).unwrap())),
                item,
            })
            .collect();
        let mut plain = Vec::new();
        write_records(
            &records,
            1 << 20,
            0,
            || BlockId::new(SessionTag::from_u32(7), 0),
            |b| {
                plain = b.to_vec();
                Ok::<(), crate::DescribeError>(())
            },
        )
        .unwrap();
        let mut out = alloc::vec![0; crate::coded_len_max(plain.len())];
        let len = code_body(&plain, BodyCodec::LZ4, &mut out).unwrap();
        out.truncate(len);
        (out, items)
    }

    fn reads(wanted: &BTreeSet<(Slot, ItemHash)>, left: u64) -> Reads<'_> {
        Reads::new(Wanted::Items(wanted), left)
    }

    /// A coded block costs its decoded bytes and the records kept, not its coded length: a budget that covers the
    /// coded bytes only takes nothing (reading side review 2, point 5).
    #[test]
    fn decoded_and_kept_bytes_are_spent() {
        let (block, items) = coded(8, 4000);
        let b = Block::read(&block).unwrap();
        assert!(b.is_coded());
        let e = IndexEntry::of_block(0, &b).unwrap();
        let slot = Slot::State {
            track: TrackNum::new(5),
        };
        let wanted: BTreeSet<_> = items.iter().map(|i| (slot, ItemHash::of(i))).collect();
        let mut r = reads(&wanted, wide(block.len()));
        assert_eq!(kept(&b, &e, &mut r), Read::Spent);
        let decoded = 8 * 4000 + 200;
        let mut r = reads(&wanted, decoded);
        assert_eq!(
            kept(&b, &e, &mut r),
            Read::Spent,
            "the records kept are spent too"
        );
        let mut r = reads(&wanted, 2 * decoded);
        assert!(matches!(kept(&b, &e, &mut r), Read::Kept { records: k, .. } if k.len() == 8));
    }

    /// [TapeReader::states_in] with a lookup of its own per track, which reads a block again for each track in it.
    pub(in crate::reader) fn states_one_by_one<S: ByteSource>(
        r: &TapeReader<S>,
        i: usize,
        before: u64,
    ) -> Vec<(TrackNum, Option<StateItem>)> {
        let ix = r.state_index(i, Scope::All).unwrap();
        ix.slots(before, |s| matches!(s, Slot::State { .. }))
            .into_iter()
            .map(|slot| {
                let Slot::State { track } = slot else {
                    unreachable!("a state slot")
                };
                let candidates: Vec<_> = ix.of_slot(slot, before).rev().collect();
                let found = r.first_good(i, &candidates).unwrap();
                let whole = found.lost.is_empty();
                let item = found.item.filter(|s| {
                    let piece = r.piece(i).unwrap();
                    whole && r.uncovered(piece, s.offset..before).unwrap().is_empty()
                });
                (track, item)
            })
            .collect()
    }

    /// States looked up together by block answer under any budget as each looked up alone: the records of the others
    /// in a block never use up a track's own.
    #[test]
    fn states_looked_up_together_keep_a_budget_each() {
        use crate::{
            Definitions, Describe, GroupItem, GroupPut, OpenOptions, Segment, SyncPolicy,
            TapeWriter, TrackRepeat, track_key,
        };
        let mut defs = Definitions::new();
        crate::tests::hold(
            &mut defs,
            &crate::tests::test_definitions(ClockNum::new(1), &[])[..],
        )
        .unwrap();
        let tracks: Vec<TrackNum> = (1..=8)
            .map(|k| {
                let batch = crate::tests::test_definitions(ClockNum::new(1), &[k]);
                let Describe::Track(t) = &batch[1] else {
                    unreachable!("the second is the track")
                };
                let mut t = t.clone();
                t.key = track_key(0xbd, &[Segment::Index(k)]);
                t.repeat = TrackRepeat::State(crate::StatePolicy::DEFAULT);
                crate::tests::hold(&mut defs, &[Describe::Track(t)]).unwrap();
                TrackNum::new(k)
            })
            .collect();
        let items: Vec<Vec<u8>> = (0..8).map(|k| alloc::vec![k; 300]).collect();
        let puts: Vec<GroupPut<'_>> = tracks
            .iter()
            .zip(&items)
            .map(|(track, item)| GroupPut {
                track: *track,
                ticks: 1,
                item: GroupItem::State(item),
            })
            .collect();
        let mut w = TapeWriter::create_on(crate::MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        w.put_group(&defs, &puts).unwrap();
        let bytes = tape.to_vec().unwrap();
        let mut answers = BTreeSet::new();
        for budget in (0..20_000).step_by(100) {
            let options = OpenOptions {
                state_read_max: exact_units::Bytes::new(budget),
                ..OpenOptions::default()
            };
            let r = TapeReader::open_with(&bytes[..], options).unwrap();
            let states = r.states_in(0, u64::MAX).unwrap();
            assert_eq!(states, states_one_by_one(&r, 0, u64::MAX), "{budget} bytes");
            answers.insert(states.iter().filter(|(_, s)| s.is_some()).count());
        }
        assert!(answers.contains(&0) && answers.contains(&8), "{answers:?}");
    }

    /// A coded body's decoded length is charged before it is decoded: a damaged body over the budget is the budget's
    /// answer, never decoded (reading side review 3, point 4).
    #[test]
    fn the_decoded_length_is_charged_first() {
        let (mut block, items) = coded(8, 4000);
        let n = block.len();
        // the lz4 sequences garbled, the head that states the decoded length kept
        block[n - 40..n - 4].fill(0xFF);
        let crc = crate::CRC.checksum(&block[..n - 4]);
        block[n - 4..].copy_from_slice(&crc.to_le_bytes());
        let b = Block::read(&block).unwrap();
        let e = IndexEntry::of_block(0, &b).unwrap();
        let slot = Slot::State {
            track: TrackNum::new(5),
        };
        let wanted: BTreeSet<_> = items.iter().map(|i| (slot, ItemHash::of(i))).collect();
        let left = 8 * 4000;
        let mut r = reads(&wanted, left);
        assert_eq!(kept(&b, &e, &mut r), Read::Spent);
        assert_eq!(r.left, left, "nothing spent on a body that doesn't fit");
        let mut r = reads(&wanted, u64::MAX);
        assert_eq!(
            kept(&b, &e, &mut r),
            Read::Bad,
            "with room it decodes and is damaged"
        );
    }

    /// A lookup keeps only the records it may return: one wanted record of eight costs its own bytes alone.
    #[test]
    fn only_the_records_wanted_are_kept() {
        let (block, items) = coded(8, 4000);
        let b = Block::read(&block).unwrap();
        let e = IndexEntry::of_block(0, &b).unwrap();
        let slot = Slot::State {
            track: TrackNum::new(5),
        };
        let wanted = BTreeSet::from([(slot, ItemHash::of(&items[3]))]);
        let mut r = reads(&wanted, u64::MAX);
        let Read::Kept { records: k, .. } = kept(&b, &e, &mut r) else {
            panic!("the block reads");
        };
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].3, items[3]);
        let mut buf = Vec::new();
        let decoded = wide(b.decode(&mut buf).unwrap().len());
        assert_eq!(u64::MAX - r.left, decoded + 4000);
    }

    /// Every key of one large group taken by one lookup: the group's blocks are walked once, not once per key.
    #[test]
    fn a_lookup_walks_a_group_once() {
        use crate::{Describe, GroupItem, GroupPut, SyncPolicy, TapeWriter, TrackRepeat};

        let track = TrackNum::new(1);
        let mut described = crate::tests::test_definitions(crate::ClockNum::new(1), &[1]);
        for d in &mut described {
            if let Describe::Track(t) = d
                && t.number == track
            {
                t.repeat = TrackRepeat::KEYED;
            }
        }
        let mut defs = crate::Definitions::new();
        crate::tests::hold(&mut defs, &described).unwrap();
        let keys: Vec<Vec<u8>> = (0..3000u32)
            .map(|n| alloc::format!("{n:05}").into_bytes())
            .collect();
        let value = [7u8; 1000];
        let puts: Vec<GroupPut<'_>> = keys
            .iter()
            .map(|key| GroupPut {
                track,
                ticks: 1,
                item: GroupItem::Key(KeyedItem {
                    key,
                    value: Some(&value),
                }),
            })
            .collect();
        let mut w = TapeWriter::create_on(crate::MemSink::new(), SyncPolicy::None);
        let tape = w.sink().tape();
        assert!(w.put_group(&defs, &puts).unwrap().into_iter().all(|p| p));
        let bytes = tape.to_vec().unwrap();
        let r = TapeReader::open(&bytes[..]).unwrap();

        let ix = r.state_index(0, Scope::Track(track)).unwrap();
        let wanted: BTreeSet<_> = ix.entries.iter().map(|(_, s)| (s.slot, s.hash)).collect();
        let mut reads = reads(&wanted, u64::MAX);
        for (e, s) in &ix.entries {
            let taken = r.take(0, e, s, &mut reads).unwrap();
            assert!(matches!(taken, Taken::Item(_)));
        }
        let (records, blocks) = (wide(ix.entries.len()), wide(reads.blocks.len()));
        assert_eq!(records, 3000);
        assert!(blocks > 40, "{blocks} blocks");
        let steps = reads.groups.steps();
        assert!(
            steps <= 2 * records + 4 * blocks,
            "{steps} steps for {records} records in {blocks} blocks"
        );
        assert_eq!(
            r.keys_at(0, track, b"", u64::MAX).unwrap().items.len(),
            3000
        );
    }

    /// The stretches the index doesn't cover: the gaps, what lies past a cut, a place past the end.
    #[test]
    fn uncovered_stretches() {
        let mut p = PieceInfo::new(100, Found::Scan { scanned: 0 });
        p.end = 1100;
        p.gaps = alloc::vec![(300, 50)];
        assert_eq!(uncovered(&p, 0..u64::MAX), alloc::vec![200..250; 1]);
        assert_eq!(uncovered(&p, 250..u64::MAX), []);
        assert_eq!(uncovered(&p, 0..2000), [200..250, 1000..2000]);
        assert_eq!(uncovered(&p, 0..900), alloc::vec![200..250; 1]);
        p.cut = Some(900);
        assert_eq!(uncovered(&p, 0..u64::MAX), [200..250, 800..u64::MAX]);
        assert_eq!(uncovered(&p, 0..850), [200..250, 800..850]);
    }

    /// An entry of a state record of `slot` holding `item` in a block at `offset`.
    pub(in crate::reader) fn entry(
        offset: u64,
        slot: Slot,
        item: &[u8],
    ) -> (IndexEntry, StateEntry) {
        let e = IndexEntry {
            offset,
            len: 0,
            kind: crate::BlockKind::Records,
            level: 0,
            tree: 0,
            track_id: STATE_TRACK_ID,
            number: 0,
            second: 0,
            first_item: crate::ItemNum::new(0),
            count: 0,
            first_tick: 0,
            last_tick: 0,
            latest_end: 0,
            repeat: false,
            relation_break: false,
            grid_start: false,
            unit: crate::piece::UnitHash::NONE,
            unhashed: false,
            range: None,
            tile: None,
            key: None,
            deleted: false,
        };
        (
            e,
            StateEntry {
                slot,
                hash: ItemHash::of(item),
                ticks: 0,
                deleted: false,
            },
        )
    }

    /// A reader holds at most its budget of sorted entries over all pieces, the least recently used out first; a
    /// piece over the budget alone is not held (reading side review 3, point 5).
    #[test]
    fn the_state_cache_keeps_a_budget_over_all_pieces() {
        let index = |n: u64| {
            let slot = Slot::State {
                track: TrackNum::new(5),
            };
            StateIndex::new((0..n).map(|k| entry(k, slot, b"x")).collect())
        };
        let cache = StateCache::new(10);
        cache.put(100, Scope::All, index(4));
        cache.put(200, Scope::All, index(4));
        assert_eq!(cache.held(), (8, alloc::vec![100, 200]));
        // piece 100 used: piece 200 is the least recently used
        assert!(cache.get(100, Scope::All).is_some());
        cache.put(300, Scope::All, index(4));
        assert_eq!(cache.held(), (8, alloc::vec![100, 300]));
        assert!(cache.get(200, Scope::All).is_none());
        // one piece over the budget alone: returned, not held
        assert_eq!(cache.put(400, Scope::All, index(11)).entries.len(), 11);
        assert_eq!(cache.held(), (8, alloc::vec![100, 300]));
        // a piece that takes the whole budget leaves nothing else
        cache.put(500, Scope::All, index(10));
        assert_eq!(cache.held(), (10, alloc::vec![500]));
    }

    /// The sorted entries find a slot's entries before a place and an item's entries by binary search.
    #[test]
    fn the_sorted_index_finds_slots_and_hashes() {
        let (a, b) = (
            Slot::State {
                track: TrackNum::new(5),
            },
            Slot::Track {
                number: TrackNum::new(2),
            },
        );
        let ix = StateIndex::new(alloc::vec![
            entry(10, a, b"x"),
            entry(20, b, b"t"),
            entry(30, a, b"y"),
            entry(40, a, b"x"),
        ]);
        let offsets = |it: &mut dyn Iterator<Item = &(IndexEntry, StateEntry)>| {
            it.map(|(e, _)| e.offset).collect::<Vec<_>>()
        };
        assert_eq!(offsets(&mut ix.of_slot(a, 40)), [10, 30]);
        assert_eq!(offsets(&mut ix.of_slot(a, u64::MAX)), [10, 30, 40]);
        assert_eq!(offsets(&mut ix.of_slot(b, 20)), Vec::<u64>::new());
        assert_eq!(offsets(&mut ix.of_hash(ItemHash::of(b"x"))), [10, 40]);
        assert_eq!(ix.definition_slots(u64::MAX), [b]);
        assert_eq!(ix.definition_slots(20), Vec::<Slot>::new());
    }
}
