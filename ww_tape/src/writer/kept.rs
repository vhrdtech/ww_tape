//! The newest item of each state track a [TapeWriter](super::TapeWriter) has placed, kept so that a cut carries it
//! into the next piece beside the track's definition ([super::carried]).
//!
//! A state put once and never again lies only in the piece that holds it. The next piece carries it, so a reader of
//! that piece alone finds the state in force, as it finds the track's definition.
//!
//! - **Learned from the blocks placed.** Every state record of every block placed, a resume's replay included, sets
//!   its track's newest item. The blocks before the close of a resumed closed piece aren't replayed: their items are
//!   read through its index before the next cut. A chain's resume puts the items of the pieces before under them.
//! - **Cap.** The items kept take at most [NearPolicy::kept_bytes_max](super::NearPolicy::kept_bytes_max) bytes; past
//!   it the item placed longest ago is forgotten. A forgotten item isn't carried: the next put of its track writes it
//!   again, and [Closed::states_unknown](super::Closed::states_unknown) counts the tracks a cut found without one.
//! - **Keyed state.** A keyed state track keeps every live key ([Keys]), never forgotten: a cut carries them all. The
//!   keys are complete when the writer saw every record of the track since its first, directly or through the
//!   pieces before ([Keys::complete]); a cut marks the track's row then ([TrackStart::keys_carried]). The keyed
//!   items count against the cap first, so the plain items are forgotten to make room for them; the writer refuses a
//!   put that would bring the keyed items alone past it ([CarryLimit::KeptBytes](super::CarryLimit::KeptBytes)).
//!
//! [TrackStart::keys_carried]: crate::piece::TrackStart::keys_carried

use crate::TrackNum;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;

use alloc::vec::Vec;

use crate::ClockTime;
use crate::index::{ListKey, PutKey, TrackIdent};
use crate::state::{ItemHash, KeyId, KeyedItem};

/// Bytes of state items a writer keeps for its cuts by default ([NearPolicy::kept_bytes_max](super::NearPolicy)):
/// 64 MiB.
pub const KEPT_BYTES_MAX: exact_units::Bytes<u64> = exact_units::Bytes::new(64 << 20);

/// The newest item of one state track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct State {
    /// The track the number stood for when the item was placed
    pub(crate) key: TrackIdent,
    pub(crate) at: Option<ClockTime>,
    pub(crate) item: Arc<[u8]>,
    pub(crate) hash: ItemHash,
    /// How many items were placed before it: its age
    placed: u64,
}

/// The live keys of one keyed state track, see the [module docs](self).
#[derive(Clone, Debug)]
pub(crate) struct Keys {
    /// The track the number stood for when its records were placed
    pub(crate) key: TrackIdent,
    /// The newest record of each live key, by key: its keyed item
    pub(crate) live: BTreeMap<Vec<u8>, State>,
    /// The live keys by their id, each of them: a key of another key's id collides
    ids: BTreeMap<KeyId, BTreeSet<Vec<u8>>>,
    /// The keys deleted while the keys are not complete: older keys taken after these ([Kept::after]) stay deleted
    gone: BTreeSet<Vec<u8>>,
    /// Records of the piece's carry that isn't marked whole, by key: stale where an older piece holds a newer record of
    /// the key, so they are compared with the older keys ([Self::take_carried])
    carried: BTreeMap<Vec<u8>, State>,
    /// Bytes of the keys in [Self::gone], counted under the bytes kept ([Kept::trim])
    gone_bytes: usize,
    /// Older keys are never taken after these: none can follow ([Kept::seal_keys]), or the keys deleted since were
    /// forgotten to keep within the bytes kept
    sealed: bool,
    /// Bytes of the live keys' items
    bytes: usize,
    /// Every record of the track since its first was seen: the live keys are all of them
    pub(crate) complete: bool,
    /// A record of the track didn't read: the keys stay incomplete whatever older keys are taken after them
    doubted: bool,
}

impl Keys {
    fn new(key: TrackIdent, complete: bool) -> Self {
        Self {
            key,
            live: BTreeMap::new(),
            ids: BTreeMap::new(),
            gone: BTreeSet::new(),
            carried: BTreeMap::new(),
            gone_bytes: 0,
            sealed: false,
            bytes: 0,
            complete,
            doubted: false,
        }
    }

    /// The live keys of id `id`: more than one only where records put without the writer's check hold them.
    pub(crate) fn id_keys(&self, id: KeyId) -> impl Iterator<Item = &[u8]> {
        self.ids.get(&id).into_iter().flatten().map(Vec::as_slice)
    }

    /// Key `key` is live: listed under its id.
    fn list_id(&mut self, key: &[u8]) {
        if let Some(id) = KeyId::of(key) {
            self.ids.entry(id).or_default().insert(key.to_vec());
        }
    }

    /// The live keys.
    pub(crate) fn count(&self) -> usize {
        self.live.len()
    }

    /// Take the keyed record `item` at `at` (its key and value, or a deletion), placed as the `placed`th item.
    fn take(&mut self, keyed: KeyedItem<'_>, at: Option<ClockTime>, item: &[u8], placed: u64) {
        self.remove(keyed.key);
        self.carried.remove(keyed.key);
        if keyed.value.is_none() {
            if !self.complete && !self.sealed && self.gone.insert(keyed.key.to_vec()) {
                self.gone_bytes = self.gone_bytes.saturating_add(keyed.key.len());
            }
            return;
        }
        if self.gone.remove(keyed.key) {
            self.gone_bytes = self.gone_bytes.saturating_sub(keyed.key.len());
        }
        let state = State {
            key: self.key,
            at,
            item: Arc::from(item),
            hash: ItemHash::of(item),
            placed,
        };
        self.insert(keyed.key.to_vec(), state);
    }

    /// `state` is the newest record of key `key`, which is live.
    fn insert(&mut self, key: Vec<u8>, state: State) {
        self.remove(&key);
        self.list_id(&key);
        self.bytes = self.bytes.saturating_add(state.item.len());
        self.live.insert(key, state);
    }

    /// Take the records of [Self::carried] over the live keys. One whose key's live record is the same, or at a later
    /// time, is no news. Any other may be its piece's own put, or stale after a deletion: it is taken, and the keys are
    /// doubted, so they are never said whole.
    fn take_carried(&mut self) {
        for (k, st) in core::mem::take(&mut self.carried) {
            let ticks = |s: &State| s.at.map(|t| t.ticks);
            let known = self
                .live
                .get(&k)
                .is_some_and(|own| own.hash == st.hash || ticks(own) > ticks(&st));
            if !known {
                self.insert(k, st);
                self.doubt();
            }
        }
    }

    fn remove(&mut self, key: &[u8]) {
        if let Some(old) = self.live.remove(key) {
            self.bytes = self.bytes.saturating_sub(old.item.len());
            if let Some(id) = KeyId::of(key)
                && let Some(keys) = self.ids.get_mut(&id)
            {
                keys.remove(key);
                if keys.is_empty() {
                    self.ids.remove(&id);
                }
            }
        }
    }

    /// A record of the track didn't read: the keys may miss it.
    fn doubt(&mut self) {
        self.complete = false;
        self.doubted = true;
    }

    /// Take no older keys after these from here on, and forget the keys deleted ([Self::gone]). The carried records no
    /// older keys were compared with are the newest known of their keys.
    fn seal(&mut self) {
        self.take_carried();
        self.gone.clear();
        self.gone_bytes = 0;
        self.sealed = true;
    }

    /// These keys after `older`, the keys of the same track before them: these alone when complete, sealed or
    /// doubted (they may miss deletions of older keys), else `older`'s live keys less those these deleted, then these,
    /// complete when `older` is. The records of a carry that isn't whole are compared with all of them once no older
    /// keys are missing ([Self::take_carried]).
    fn after(mut self, older: Self) -> Self {
        if self.complete || self.sealed || self.doubted || older.key != self.key {
            return self;
        }
        let mut out = older;
        for k in self.gone.iter().chain(self.live.keys()) {
            out.carried.remove(k);
        }
        out.carried.append(&mut self.carried);
        for k in &self.gone {
            out.remove(k);
        }
        if !out.complete {
            out.gone.extend(self.gone);
        }
        for (k, st) in self.live {
            out.gone.remove(&k);
            out.insert(k, st);
        }
        if out.complete {
            out.gone.clear();
            out.take_carried();
        }
        out.gone_bytes = out
            .gone
            .iter()
            .fold(0usize, |n, k| n.saturating_add(k.len()));
        out
    }
}

/// The newest item of each state track, by track number, see the [module docs](self).
#[derive(Clone, Debug, Default)]
pub(crate) struct Kept {
    states: BTreeMap<TrackNum, State>,
    /// The tracks by when their item was placed, oldest first
    by_age: BTreeSet<(u64, TrackNum)>,
    bytes: usize,
    placed: u64,
    /// The live keys of each keyed state track, by track number
    keyed: BTreeMap<TrackNum, Keys>,
    /// Bytes of the keyed items, [Keys::bytes] of every track
    keyed_bytes: usize,
    /// Bytes of the keys deleted, [Keys::gone_bytes] of every track
    gone_bytes: usize,
    /// No older keys follow: every track's keys are sealed, those first seen later too ([Self::seal_keys])
    sealed: bool,
    /// The tracks whose keys are doubted for bytes no block explains: those the writer knew then, also when first
    /// seen later or brought by older keys ([Self::all_keys_doubted])
    doubted: BTreeSet<TrackIdent>,
    /// The tracks whose newest plain item isn't known, a newer one than any kept before these lost: none of older items
    /// is taken for it ([Self::after]) until one is placed
    unknown: BTreeSet<TrackIdent>,
    /// The newest put of each state track's list of the pieces before, for the next piece's index
    /// ([PagePuts](crate::PagePuts)): set at a cut or read from a closed piece, never learned from a record
    puts: BTreeMap<ListKey, PutKey>,
}

impl Kept {
    /// Item `item` at `at` is the newest of state track `number`, standing for `key`; at most `bytes_max` bytes stay
    /// kept, the items placed longest ago forgotten first.
    pub(crate) fn placed(
        &mut self,
        number: TrackNum,
        key: TrackIdent,
        at: Option<ClockTime>,
        item: &[u8],
        bytes_max: usize,
    ) {
        let hash = ItemHash::of(item);
        let same = self.states.get(&number).filter(|s| s.hash == hash);
        let item: Arc<[u8]> = same.map_or_else(|| Arc::from(item), |s| s.item.clone());
        self.forget(number);
        self.unknown.remove(&key);
        self.placed = self.placed.saturating_add(1);
        self.bytes = self.bytes.saturating_add(item.len());
        self.by_age.insert((self.placed, number));
        self.states.insert(
            number,
            State {
                key,
                at,
                item,
                hash,
                placed: self.placed,
            },
        );
        self.trim(bytes_max);
    }

    /// Forget the plain items placed longest ago until those, the keyed items and the keys deleted take at most
    /// `bytes_max` bytes, or no plain item is left; then, still past it, the keys deleted ([Keys::seal]).
    pub(crate) fn trim(&mut self, bytes_max: usize) {
        let total = |k: &Self| {
            k.bytes
                .saturating_add(k.keyed_bytes)
                .saturating_add(k.gone_bytes)
        };
        while total(self) > bytes_max {
            let Some((_, oldest)) = self.by_age.first().copied() else {
                break;
            };
            if let Some(key) = self.states.get(&oldest).map(|s| s.key) {
                self.lose(oldest, key);
            }
        }
        if total(self) > bytes_max && self.gone_bytes > 0 {
            self.seal_keys();
        }
    }

    /// No older keys follow ([Self::keys_after]): the keys deleted are forgotten, and keys that aren't complete stay
    /// so.
    pub(crate) fn seal_keys(&mut self) {
        if self.sealed && self.gone_bytes == 0 {
            return;
        }
        for k in self.keyed.values_mut() {
            k.seal();
        }
        self.sealed = true;
        self.sum_keyed();
    }

    /// Keyed record `item` on keyed state track `number` at `at`, standing for `key`: a value or a deletion of its
    /// key. A track first seen here starts with the keys `complete` says ([Keys::complete]); at most `bytes_max`
    /// bytes stay kept, the plain items forgotten first. An item that isn't a keyed item is passed over.
    pub(crate) fn key_placed(
        &mut self,
        number: TrackNum,
        key: TrackIdent,
        at: Option<ClockTime>,
        item: &[u8],
        complete: bool,
        bytes_max: usize,
    ) {
        let Ok(keyed) = KeyedItem::read(item) else {
            return;
        };
        self.placed = self.placed.saturating_add(1);
        let placed = self.placed;
        let keys = self.keys_entry(number, key, complete);
        keys.take(keyed, at, item, placed);
        self.sum_keyed();
        self.trim(bytes_max);
    }

    /// The keys of track `number` standing for `key`, made with `complete` when the track has none or stood for
    /// another track.
    fn keys_entry(&mut self, number: TrackNum, key: TrackIdent, complete: bool) -> &mut Keys {
        let (sealed, doubted) = (self.sealed, self.doubted.contains(&key));
        let new = || Keys {
            sealed,
            doubted,
            complete: complete && !doubted,
            ..Keys::new(key, complete)
        };
        let keys = self.keyed.entry(number).or_insert_with(new);
        if keys.key != key {
            *keys = new();
        }
        keys
    }

    /// Whether the keys of keyed state track `number`, standing for `key`, are all of them, unless doubted: given an
    /// empty set of keys when it has none yet.
    pub(crate) fn keys_known(&mut self, number: TrackNum, key: TrackIdent, complete: bool) {
        let keys = self.keys_entry(number, key, complete);
        keys.complete = complete && !keys.doubted;
    }

    /// Keyed record `item` at `at` lies in the carry of a piece that doesn't say its carry holds every key of track
    /// `number`: kept until the older keys tell whether it is stale ([Self::keys_after]).
    pub(crate) fn key_carried(
        &mut self,
        number: TrackNum,
        key: TrackIdent,
        at: Option<ClockTime>,
        item: &[u8],
    ) {
        let Ok(keyed) = KeyedItem::read(item) else {
            return;
        };
        self.placed = self.placed.saturating_add(1);
        let state = State {
            key,
            at,
            item: Arc::from(item),
            hash: ItemHash::of(item),
            placed: self.placed,
        };
        let keys = self.keys_entry(number, key, false);
        keys.carried.insert(keyed.key.to_vec(), state);
    }

    /// The live keys of tracks whose keys are complete that `older`, the keys before them, holds a record at a later
    /// time of: put again at an earlier time, or a carry that held stale records.
    pub(crate) fn keys_behind<'k>(
        &'k self,
        older: &'k Self,
    ) -> impl Iterator<Item = (TrackNum, TrackIdent, &'k [u8])> {
        let ticks = |s: &State| s.at.map(|t| t.ticks);
        self.keyed
            .iter()
            .filter(|(_, k)| k.complete)
            .filter_map(|(n, k)| Some((n, k, older.keys(*n, k.key)?)))
            .flat_map(move |(n, k, old)| {
                k.live.iter().filter_map(move |(key, st)| {
                    let before = old.live.get(key)?;
                    (ticks(before) > ticks(st)).then_some((*n, k.key, key.as_slice()))
                })
            })
    }

    /// Hold the keys `from` has of keyed state track `number` instead of these.
    pub(crate) fn replace_keys(&mut self, number: TrackNum, mut from: Self) {
        match from.keyed.remove(&number) {
            Some(k) => self.keyed.insert(number, k),
            None => self.keyed.remove(&number),
        };
        self.sum_keyed();
    }

    /// The keys of track `number` may miss some: a record of it doesn't read.
    pub(crate) fn keys_doubted(&mut self, number: TrackNum, key: TrackIdent) {
        self.keys_entry(number, key, false).doubt();
    }

    /// The keys of every keyed track among `tracks`, the tracks the writer knows, and of every track with keys may
    /// miss some: bytes no block explains may hold their records. A track first defined later can't have records
    /// there.
    pub(crate) fn all_keys_doubted(&mut self, tracks: impl IntoIterator<Item = TrackIdent>) {
        self.doubted.extend(tracks);
        for k in self.keyed.values_mut() {
            self.doubted.insert(k.key);
            k.doubt();
        }
    }

    /// Whether the keys of the track `key` stands for are doubted ([Self::all_keys_doubted]).
    pub(crate) fn is_doubted(&self, key: TrackIdent) -> bool {
        self.doubted.contains(&key)
    }

    /// The live keys of keyed state track `number` while it stands for `key`.
    pub(crate) fn keys(&self, number: TrackNum, key: TrackIdent) -> Option<&Keys> {
        self.keyed.get(&number).filter(|k| k.key == key)
    }

    /// Each keyed state track with keys, by number, and the track it stands for.
    pub(crate) fn keyed_tracks(&self) -> impl Iterator<Item = (TrackNum, TrackIdent)> + '_ {
        self.keyed.iter().map(|(n, k)| (*n, k.key))
    }

    /// Bytes of the keyed items of every track.
    pub(crate) fn keyed_bytes(&self) -> usize {
        self.keyed_bytes
    }

    fn sum_keyed(&mut self) {
        self.keyed_bytes = self
            .keyed
            .values()
            .fold(0usize, |n, k| n.saturating_add(k.bytes));
        self.gone_bytes = self
            .keyed
            .values()
            .fold(0usize, |n, k| n.saturating_add(k.gone_bytes));
    }

    /// The newest item of track `number`, standing for `key`, isn't known from here on: no older one is taken for it.
    pub(crate) fn lose(&mut self, number: TrackNum, key: TrackIdent) {
        self.forget(number);
        self.unknown.insert(key);
    }

    /// The newest plain item of every track among `tracks`, the tracks the writer knows, and of every track with one
    /// isn't known: bytes no block explains may hold a newer one ([Self::lose]).
    pub(crate) fn lose_all(&mut self, tracks: impl IntoIterator<Item = TrackIdent>) {
        self.unknown.extend(tracks);
        self.unknown.extend(self.states.values().map(|s| s.key));
        self.states.clear();
        self.by_age.clear();
        self.bytes = 0;
    }

    /// Forget the item of track `number`; an older one may be taken for it ([Self::lose] takes none).
    pub(crate) fn forget(&mut self, number: TrackNum) {
        if let Some(old) = self.states.remove(&number) {
            self.by_age.remove(&(old.placed, number));
            self.bytes = self.bytes.saturating_sub(old.item.len());
        }
    }

    /// The newest item of track `number` while it stands for `key`.
    pub(crate) fn get(&self, number: TrackNum, key: TrackIdent) -> Option<&State> {
        self.states.get(&number).filter(|s| s.key == key)
    }

    /// Go on after `older`, the items kept before these: each of them, oldest first, then each of these, at most
    /// `bytes_max` bytes. An item of `older` isn't taken for a track whose newest item isn't known here.
    pub(crate) fn after(&mut self, mut older: Self, bytes_max: usize) {
        let mut out = Self::default();
        let mut newer = core::mem::take(self);
        out.keyed = core::mem::take(&mut newer.keyed);
        out.doubted = core::mem::take(&mut newer.doubted);
        let mut unknown = core::mem::take(&mut newer.unknown);
        let lost: alloc::vec::Vec<TrackNum> = older
            .states
            .iter()
            .filter(|(_, s)| unknown.contains(&s.key))
            .map(|(n, _)| *n)
            .collect();
        for n in lost {
            older.forget(n);
        }
        unknown.append(&mut older.unknown);
        out.unknown = unknown;
        out.keys_after(older.take_keys());
        for from in [older, newer] {
            for (_, n) in &from.by_age {
                if let Some(st) = from.states.get(n) {
                    out.placed(*n, st.key, st.at, &st.item, bytes_max);
                }
            }
        }
        *self = out;
    }

    /// Go on with the keys of these after those of `older`, the keys before them ([Keys::after]); the plain items
    /// stay as they are.
    pub(crate) fn keys_after(&mut self, mut older: Self) {
        let mut keyed = core::mem::take(&mut older.keyed);
        for k in keyed.values_mut() {
            if self.doubted.contains(&k.key) {
                k.doubt();
            }
        }
        for (n, k) in core::mem::take(&mut self.keyed) {
            let k = match keyed.remove(&n) {
                Some(old) => k.after(old),
                None => k,
            };
            keyed.insert(n, k);
        }
        self.keyed = keyed;
        self.sum_keyed();
    }

    /// The keys of every keyed track, taken out: these keep the plain items alone.
    pub(crate) fn take_keys(&mut self) -> Self {
        let keyed = core::mem::take(&mut self.keyed);
        self.sum_keyed();
        Self {
            keyed,
            ..Self::default()
        }
    }

    /// Take `puts` as the newest put of each state track's list ([Self::take_puts]).
    pub(crate) fn set_puts(&mut self, puts: BTreeMap<ListKey, PutKey>) {
        self.puts = puts;
    }

    /// The newest put of each state track's list of the pieces before, taken out.
    pub(crate) fn take_puts(&mut self) -> BTreeMap<ListKey, PutKey> {
        core::mem::take(&mut self.puts)
    }

    /// Keep only the items of the tracks `keep` holds by number and key: those a next piece's head carries.
    pub(crate) fn retain(&mut self, keep: &BTreeMap<TrackNum, TrackIdent>) {
        self.puts
            .retain(|k, _| TrackNum::try_new(k.state_track).is_some_and(|n| keep.contains_key(&n)));
        let gone: alloc::vec::Vec<TrackNum> = self
            .states
            .iter()
            .filter(|(n, s)| keep.get(n) != Some(&s.key))
            .map(|(n, _)| *n)
            .collect();
        for n in gone {
            self.forget(n);
        }
        self.keyed.retain(|n, k| keep.get(n) == Some(&k.key));
        self.sum_keyed();
    }

    /// Bytes of the items kept.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OwnerId, TrackId};

    const KEY: TrackIdent = (TrackId::new(7), OwnerId::NONE);

    #[test]
    fn the_newest_item_replaces_the_one_before() {
        let mut k = Kept::default();
        k.placed(TrackNum::new(1), KEY, None, b"idle", 100);
        k.placed(TrackNum::new(1), KEY, None, b"run", 100);
        assert_eq!(&*k.get(TrackNum::new(1), KEY).unwrap().item, b"run");
        assert_eq!(k.bytes(), 3);
        assert!(
            k.get(TrackNum::new(1), (TrackId::new(8), OwnerId::NONE))
                .is_none()
        );
    }

    #[test]
    fn past_the_cap_the_oldest_is_forgotten() {
        let mut k = Kept::default();
        k.placed(TrackNum::new(1), KEY, None, b"aaaa", 8);
        k.placed(TrackNum::new(2), KEY, None, b"bbbb", 8);
        k.placed(TrackNum::new(1), KEY, None, b"cccc", 8);
        k.placed(TrackNum::new(3), KEY, None, b"dd", 8);
        assert!(k.get(TrackNum::new(2), KEY).is_none());
        assert!(k.get(TrackNum::new(1), KEY).is_some() && k.get(TrackNum::new(3), KEY).is_some());
        assert_eq!(k.bytes(), 6);
    }

    #[test]
    fn retain_drops_tracks_of_another_key() {
        let mut k = Kept::default();
        k.placed(TrackNum::new(1), KEY, None, b"a", 8);
        k.placed(TrackNum::new(2), KEY, None, b"b", 8);
        k.retain(&BTreeMap::from([
            (TrackNum::new(1), KEY),
            (TrackNum::new(2), (TrackId::new(9), OwnerId::NONE)),
        ]));
        assert!(k.get(TrackNum::new(1), KEY).is_some());
        assert!(k.get(TrackNum::new(2), KEY).is_none());
        assert_eq!(k.bytes(), 1);
    }

    /// The keyed item of `key`, its value `value`, or a deletion for None.
    fn keyed(key: &[u8], value: Option<&[u8]>) -> Vec<u8> {
        let mut out = vec![];
        KeyedItem { key, value }.encode_into(&mut out).unwrap();
        out
    }

    /// Keys deleted while a track's keys aren't complete are kept for keys older than them to follow, at most the
    /// bytes kept: past them they are forgotten, and older keys taken later can no longer bring a deleted key back.
    #[test]
    fn keys_deleted_while_incomplete_stay_within_the_bytes_kept() {
        let n = TrackNum::new(1);
        let mut older = Kept::default();
        older.key_placed(n, KEY, None, &keyed(b"/k/0", Some(b"v")), true, 1 << 20);
        let mut k = Kept::default();
        for i in 0..100u32 {
            let key = alloc::format!("/k/{i}");
            k.key_placed(n, KEY, None, &keyed(key.as_bytes(), None), false, 64);
            assert!(
                k.gone_bytes <= 64,
                "{} bytes of deleted keys kept",
                k.gone_bytes
            );
        }
        k.keys_after(older);
        let keys = k.keys(n, KEY).unwrap();
        assert!(
            keys.live.is_empty(),
            "a deleted key came back: {:?}",
            keys.live.keys()
        );
        assert!(!keys.complete, "the older keys weren't taken");
    }

    /// Once no older keys follow ([Kept::seal_keys], at each call), the keys deleted are forgotten and no more are
    /// kept.
    #[test]
    fn sealed_keys_keep_no_deleted_keys() {
        let n = TrackNum::new(1);
        let mut k = Kept::default();
        k.key_placed(n, KEY, None, &keyed(b"/a", None), false, 1 << 20);
        assert_eq!(k.gone_bytes, 2);
        k.seal_keys();
        assert_eq!(k.gone_bytes, 0);
        k.key_placed(n, KEY, None, &keyed(b"/b", None), false, 1 << 20);
        k.key_placed(
            TrackNum::new(2),
            KEY,
            None,
            &keyed(b"/c", None),
            false,
            1 << 20,
        );
        assert_eq!(k.gone_bytes, 0);
        assert!(k.keyed.values().all(|k| k.gone.is_empty()));
    }

    /// Two live keys of one id, which records put without the writer's check may hold: deleting one leaves the other
    /// listed under the id.
    #[test]
    fn every_live_key_of_an_id_stays_listed() {
        // two keys of one id, from the collision pair of ww_tape_tests' keyed_carry.rs
        let a = 0x2f73_746f_7265_2f6b_dc4f_5a16_d038_5228u128.to_be_bytes();
        let b = 0x2f73_746f_7265_2f6b_c181_e23c_3f48_f913u128.to_be_bytes();
        let id = KeyId::of(&a).unwrap();
        assert_eq!(KeyId::of(&b), Some(id), "the pair shares an id");
        let n = TrackNum::new(1);
        let mut k = Kept::default();
        k.key_placed(n, KEY, None, &keyed(&a, Some(b"1")), true, 1 << 20);
        k.key_placed(n, KEY, None, &keyed(&b, Some(b"2")), true, 1 << 20);
        k.key_placed(n, KEY, None, &keyed(&b, None), true, 1 << 20);
        let keys = k.keys(n, KEY).unwrap();
        assert_eq!(keys.id_keys(id).collect::<Vec<_>>(), [&a[..]]);
    }

    /// The keys of track 1 after `older`'s, those of a piece whose carry isn't marked whole and holds `/a` = `value` at
    /// `ticks`: the value of `/a` then, and whether the keys are complete.
    fn after_a_carry(older: &Kept, value: &[u8], ticks: i64) -> (Vec<u8>, bool) {
        let n = TrackNum::new(1);
        let at = Some(ClockTime::new(crate::ClockNum::new(1), ticks));
        let mut k = Kept::default();
        k.key_carried(n, KEY, at, &keyed(b"/a", Some(value)));
        k.keys_after(older.clone());
        k.seal_keys();
        let keys = k.keys(n, KEY).unwrap();
        let item = &keys.live[b"/a".as_slice()].item;
        let value = KeyedItem::read(item).unwrap().value.unwrap();
        (value.to_vec(), keys.complete)
    }

    /// A record in a carry that isn't marked whole is stale when the older keys hold a later one. One they don't
    /// explain may be the piece's own put: it is kept, and the keys are never said whole.
    #[test]
    fn a_carried_record_is_stale_only_behind_a_later_one() {
        let n = TrackNum::new(1);
        let at = |ticks| Some(ClockTime::new(crate::ClockNum::new(1), ticks));
        let mut older = Kept::default();
        older.key_placed(n, KEY, at(5), &keyed(b"/a", Some(b"new")), true, 1 << 20);
        assert_eq!(after_a_carry(&older, b"old", 3), (b"new".to_vec(), true));
        assert_eq!(after_a_carry(&older, b"new", 5), (b"new".to_vec(), true));
        assert_eq!(after_a_carry(&older, b"own", 7), (b"own".to_vec(), false));
        older.key_placed(n, KEY, at(6), &keyed(b"/a", None), true, 1 << 20);
        assert_eq!(after_a_carry(&older, b"own", 7), (b"own".to_vec(), false));
        assert_eq!(
            after_a_carry(&Kept::default(), b"old", 3),
            (b"old".to_vec(), false)
        );
    }
}
