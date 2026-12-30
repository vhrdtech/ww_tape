//! State tracks and keyed state tracks on a clock that counts places in an order (TRACK-18, TRACK-8): a store of edits
//! whose tick is the edit's number, each a group of the edit's record on a plain track and the keys it changed on two
//! keyed ones. Puts, copies, cuts, resumes after a close and after a crash at every block, the lookups by tick and by
//! place in every piece, the same through a mux, and random edits against a naive model.

use std::collections::BTreeMap;

use ww_tape::{
    ChainOptions, Definitions, GroupPut, KeyId, MemPieces, OwnerId, PieceChain, PieceTapes, Slot,
    StatePolicy, TapeReader, TapeSink, TrackNum, TrackRepeat, TrackSpec,
};
use ww_tape_mux::{MuxOptions, TapeMux};

use crate::keyed_carry::boundaries;
use crate::order_clock::{column, options, rows, tapes};
use crate::reclose::Rng;

const OWNER: OwnerId = OwnerId([0x0e; 32]);
const BOTH: [PieceTapes; 2] = [PieceTapes::Each, PieceTapes::One];

type Keys = BTreeMap<Vec<u8>, Vec<u8>>;
/// Keys an edit changes, with their values, None for a deletion.
type Changes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// The store's tracks: the edits' records, and two sets of keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tracks {
    record: TrackNum,
    keyed: [TrackNum; 2],
}

/// The specs of the store's tracks on `clock`, the record's first.
fn specs(clock: ww_tape::ClockNum, policy: StatePolicy) -> [TrackSpec<'static>; 3] {
    let of = |name, repeat| TrackSpec {
        repeat,
        ..column(clock, name, None)
    };
    [
        of("edits", TrackRepeat::State(policy)),
        of("parts", TrackRepeat::Keyed(policy)),
        of("nets", TrackRepeat::Keyed(policy)),
    ]
}

fn define(defs: &mut Definitions, policy: StatePolicy) -> Tracks {
    let clock = defs.define_clock(rows()).unwrap();
    let [record, a, b] = specs(clock, policy).map(|s| defs.define_track(s).unwrap());
    Tracks {
        record,
        keyed: [a, b],
    }
}

/// One edit: its number, its record and the keys it changes on each keyed track.
#[derive(Clone, Debug)]
struct Edit {
    tick: i64,
    record: Vec<u8>,
    changes: [Changes; 2],
}

impl Edit {
    fn new(tick: i64, parts: &[(&str, Option<&str>)], nets: &[(&str, Option<&str>)]) -> Self {
        let own = |c: &[(&str, Option<&str>)]| {
            c.iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v.map(|v| v.as_bytes().to_vec())))
                .collect()
        };
        Self {
            tick,
            record: format!("edit {tick}").into_bytes(),
            changes: [own(parts), own(nets)],
        }
    }

    /// The edit's group: its record first, then its keys.
    fn puts(&self, t: Tracks) -> Vec<GroupPut<'_>> {
        let mut out = vec![GroupPut::state(t.record, self.tick, &self.record)];
        for (track, changes) in t.keyed.into_iter().zip(&self.changes) {
            out.extend(changes.iter().map(|(k, v)| match v {
                Some(v) => GroupPut::key(track, self.tick, k, v),
                None => GroupPut::delete_key(track, self.tick, k),
            }));
        }
        out
    }
}

/// What is in force after an edit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    record: Option<Vec<u8>>,
    keys: [Keys; 2],
}

/// The naive model: the state in force at `tick`, by applying every edit up to it.
fn in_force(edits: &[Edit], tick: i64) -> State {
    let mut s = State::default();
    for e in edits.iter().filter(|e| e.tick <= tick) {
        s.record = Some(e.record.clone());
        for (keys, changes) in s.keys.iter_mut().zip(&e.changes) {
            for (k, v) in changes {
                match v {
                    Some(v) => keys.insert(k.clone(), v.clone()),
                    None => keys.remove(k),
                };
            }
        }
    }
    s
}

/// A chain in memory with its definitions.
struct Store {
    mem: MemPieces,
    chain: PieceChain<MemPieces>,
    defs: Definitions,
    t: Tracks,
    policy: StatePolicy,
    options: ChainOptions,
}

impl Store {
    fn create(options: ChainOptions, policy: StatePolicy) -> Self {
        let mem = MemPieces::new();
        let chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options.clone()).unwrap();
        let mut defs = Definitions::new();
        let t = define(&mut defs, policy);
        Self {
            mem,
            chain,
            defs,
            t,
            policy,
            options,
        }
    }

    fn plain(tapes: PieceTapes) -> Self {
        Self::create(options(tapes), StatePolicy::DEFAULT)
    }

    /// Put `e` as one group: which puts wrote.
    fn edit(&mut self, e: &Edit) -> Vec<bool> {
        self.chain.put_group(&self.defs, &e.puts(self.t)).unwrap()
    }

    fn cut(&mut self) {
        self.chain.cut_now(&self.defs).unwrap();
    }

    /// Resume the chain that `mem` holds and define the tracks again: each has its number from before.
    fn resume(mem: MemPieces, options: ChainOptions, policy: StatePolicy, t: Tracks) -> Self {
        let (chain, resumed) =
            PieceChain::resume_on(mem.clone(), OWNER, 0, options.clone()).unwrap();
        let mut defs = Definitions::with_numbers(resumed.numbers);
        assert_eq!(define(&mut defs, policy), t);
        Self {
            mem,
            chain,
            defs,
            t,
            policy,
            options,
        }
    }

    fn close_and_resume(self) -> Self {
        self.chain.close().unwrap();
        Self::resume(self.mem, self.options, self.policy, self.t)
    }

    /// Drop the chain unclosed with its last tape cut to `len` bytes.
    fn crash(self, len: usize) -> Torn {
        drop(self.chain);
        let last = tapes(&self.mem).len() as u64 - 1;
        let mut sink = self.mem.reopen(&last).unwrap().unwrap();
        sink.truncate(len as u64).unwrap();
        drop(sink);
        Torn {
            mem: self.mem,
            t: self.t,
            policy: self.policy,
            options: self.options,
        }
    }

    fn close(self) -> Vec<Vec<u8>> {
        self.chain.close().unwrap();
        tapes(&self.mem)
    }

    /// The bytes of the last tape so far.
    fn len(&self) -> usize {
        tapes(&self.mem).last().unwrap().len()
    }
}

/// A chain after a crash, not resumed yet.
struct Torn {
    mem: MemPieces,
    t: Tracks,
    policy: StatePolicy,
    options: ChainOptions,
}

impl Torn {
    fn resume(self) -> Store {
        Store::resume(self.mem, self.options, self.policy, self.t)
    }
}

fn key_slot(track: TrackNum, key: &[u8]) -> Slot {
    Slot::Keyed {
        track,
        key: KeyId::of(key).unwrap(),
    }
}

/// The value of `key` in force at `tick` in piece `i`, None for a deletion and no record; and whether it is whole.
fn key_at_tick(
    r: &TapeReader<&[u8]>,
    i: usize,
    track: TrackNum,
    key: &[u8],
    tick: i64,
) -> (Option<Vec<u8>>, bool) {
    let found = r.state_at_tick(i, key_slot(track, key), tick).unwrap();
    let value = found.item.as_ref().and_then(|s| {
        assert!(s.at.unwrap().ticks <= tick);
        let k = s.keyed().unwrap();
        assert_eq!(k.key, key);
        k.value.map(<[u8]>::to_vec)
    });
    (value, found.is_whole())
}

/// The record in force at `tick` in piece `i`.
fn record_at_tick(r: &TapeReader<&[u8]>, i: usize, t: Tracks, tick: i64) -> Option<Vec<u8>> {
    let slot = Slot::State { track: t.record };
    let found = r.state_at_tick(i, slot, tick).unwrap();
    found.item.map(|s| s.item)
}

/// The live keys of `track` in piece `i` before the block at `offset`, and whether they are whole.
fn keys_at(r: &TapeReader<&[u8]>, i: usize, track: TrackNum, offset: u64) -> (Keys, bool) {
    let at = r.keys_at(i, track, b"", offset).unwrap();
    let keys = at
        .items
        .iter()
        .map(|(k, s)| (k.clone(), s.keyed().unwrap().value.unwrap().to_vec()))
        .collect();
    (keys, at.is_whole())
}

/// Where the first record of each edit piece `i` holds starts, by the edit's tick; a carried one among them.
fn edits_in(r: &TapeReader<&[u8]>, i: usize, t: Tracks) -> BTreeMap<i64, u64> {
    let mut out = BTreeMap::new();
    for (e, s) in r.state_entries(i).unwrap() {
        if s.slot == (Slot::State { track: t.record }) {
            let at = out.entry(s.ticks).or_insert(e.offset);
            *at = e.offset.min(*at);
        }
    }
    out
}

/// The tick of the newest edit a reader of `tapes` shows, None with none.
fn newest(tapes: &[Vec<u8>], t: Tracks) -> Option<i64> {
    let mut out = None;
    for bytes in tapes {
        let Ok(r) = TapeReader::open(&bytes[..]) else {
            continue;
        };
        for i in 0..r.pieces().len() {
            let slot = Slot::State { track: t.record };
            let found = r.state_at_tick(i, slot, i64::MAX).unwrap();
            out = out.max(found.item.map(|s| s.at.unwrap().ticks));
        }
    }
    out
}

/// Every key an edit names, of each keyed track.
fn keys_named(edits: &[Edit]) -> [Vec<Vec<u8>>; 2] {
    [0, 1].map(|n| {
        let mut keys: Vec<_> = edits
            .iter()
            .flat_map(|e| e.changes[n].iter().map(|(k, _)| k.clone()))
            .collect();
        keys.sort();
        keys.dedup();
        keys
    })
}

/// Whether piece `i` names the keys of both keyed tracks not whole.
fn lacks_keys(r: &TapeReader<&[u8]>, i: usize, t: Tracks) -> bool {
    t.keyed.iter().all(|n| !keys_at(r, i, *n, u64::MAX).1)
}

/// Piece `i` of `r` under comparison with the model.
struct PieceOf<'a> {
    r: &'a TapeReader<&'a [u8]>,
    i: usize,
    t: Tracks,
    /// Every lookup must be whole; else one that isn't is passed over
    whole: bool,
    what: &'a str,
}

impl PieceOf<'_> {
    /// Compare the record and every key of `named` at each tick from before `first` to past `last`, the first and the
    /// last edit the piece holds: how many key lookups were compared.
    fn by_tick(&self, edits: &[Edit], named: &[Vec<Vec<u8>>; 2], first: i64, last: i64) -> usize {
        let mut compared = 0;
        for tick in (first - 2..=last + 2).chain([i64::MIN, i64::MAX]) {
            let what = format!("{}, tick {tick}", self.what);
            let want = in_force(edits, tick.min(last));
            let record = record_at_tick(self.r, self.i, self.t, tick);
            assert_eq!(record, want.record.filter(|_| tick >= first), "{what}");
            for n in [0, 1] {
                for key in &named[n] {
                    let track = self.t.keyed[n];
                    let (got, is_whole) = key_at_tick(self.r, self.i, track, key, tick);
                    let name = key.escape_ascii();
                    assert!(is_whole || !self.whole, "{what}, {name}");
                    if is_whole && (tick >= first || got.is_some()) {
                        assert_eq!(got.as_ref(), want.keys[n].get(key), "{what}, {name}");
                        compared += 1;
                    }
                }
            }
        }
        compared
    }

    /// Compare the live keys before the block at `offset` with those in force at `tick`: how many.
    fn by_place(&self, edits: &[Edit], tick: i64, offset: u64) -> usize {
        let what = format!("{}, before {offset}", self.what);
        let want = in_force(edits, tick);
        let mut compared = 0;
        for (track, want) in self.t.keyed.into_iter().zip(want.keys) {
            let (got, is_whole) = keys_at(self.r, self.i, track, offset);
            assert!(is_whole || !self.whole, "{what}");
            if is_whole {
                assert_eq!(got, want, "{what}");
                compared += got.len();
            }
        }
        compared
    }
}

/// Check every lookup in every piece of `tapes` against the model: at each tick from before the piece's first edit
/// (the carried one, in a later piece) to past its last, and at each edit's place. Before the edit a later piece
/// starts from it knows a key only where its carried value was in force then already.
///
/// With `whole` the chain was closed: every lookup is whole, each piece goes on from the edit the one before ended
/// with, and the last ends with the newest edit. Without, a crash tore the end: a lookup that isn't whole says so and
/// is passed over. How many key lookups were compared.
fn check(tapes: &[Vec<u8>], t: Tracks, edits: &[Edit], whole: bool, what: &str) -> usize {
    let done = compare(tapes, t, edits, whole, what);
    let bare = done.bare;
    assert!(!whole || bare == 0, "{what}: {bare} without a carry");
    done.lookups
}

/// What [compare] saw: the key lookups compared, and the pieces of a closed chain without their carry.
struct Compared {
    lookups: usize,
    bare: usize,
}

/// [check] of a chain that may hold pieces a crash left without their carry and a close then ended before the next put:
/// such a piece starts with the next edit, or holds none, and names its keys not whole.
fn compare(tapes: &[Vec<u8>], t: Tracks, edits: &[Edit], whole: bool, what: &str) -> Compared {
    let named = keys_named(edits);
    let mut before: Option<i64> = None;
    let (mut compared, mut bare) = (0, 0);
    let mut piece = 0;
    for bytes in tapes {
        let Ok(r) = TapeReader::open(&bytes[..]) else {
            assert!(!whole, "{what}: a closed tape opens");
            continue;
        };
        for i in 0..r.pieces().len() {
            piece += 1;
            let what = format!("{what}, piece {piece}");
            let held = edits_in(&r, i, t);
            // the ticks a reader shows: a torn group's are in the index's entries alone
            let shown = record_at_tick(&r, i, t, i64::MAX);
            let (Some((&first, _)), true) = (held.first_key_value(), shown.is_some()) else {
                assert!(
                    !whole || lacks_keys(&r, i, t),
                    "{what}: no edit, keys whole"
                );
                bare += 1;
                continue;
            };
            let last = edits
                .iter()
                .map(|e| e.tick)
                .filter(|n| held.contains_key(n))
                .max();
            let last = last.unwrap();
            let carried = before.is_none_or(|n| n == first);
            if whole {
                assert!(r.verify(i).unwrap().holds, "{what}");
                assert!(
                    carried || (before < Some(first) && lacks_keys(&r, i, t)),
                    "{what}: starts with edit {first} after {before:?}"
                );
                bare += usize::from(!carried);
            }
            let of = PieceOf {
                r: &r,
                i,
                t,
                whole: whole && carried,
                what: &what,
            };
            compared += of.by_tick(edits, &named, first, last);
            // the state before each edit put in the piece, and at its end
            let places = held.iter().skip(usize::from(before.is_some()));
            let places = places.filter(|(n, _)| **n <= last);
            for (tick, offset) in places.map(|(n, o)| (*n - 1, *o)) {
                compared += of.by_place(edits, tick, offset);
            }
            compared += of.by_place(edits, last, u64::MAX);
            before = Some(last);
        }
    }
    if whole {
        assert_eq!(
            before,
            edits.last().map(|e| e.tick),
            "{what}: its last edit"
        );
    }
    Compared {
        lookups: compared,
        bare,
    }
}

/// Six edits ten ticks apart: keys put on both keyed tracks, one key's name on both, changes, a deletion on each and
/// a key put again after its deletion.
fn six() -> Vec<Edit> {
    vec![
        Edit::new(
            10,
            &[("r1", Some("10k")), ("r2", Some("1k"))],
            &[("gnd", Some("a"))],
        ),
        Edit::new(
            20,
            &[("r1", Some("22k"))],
            &[("r1", Some("net")), ("vcc", Some("b"))],
        ),
        Edit::new(30, &[("r2", None), ("c1", Some(""))], &[]),
        Edit::new(40, &[], &[("gnd", None)]),
        Edit::new(50, &[("r2", Some("2k"))], &[("vcc", Some("c"))]),
        Edit::new(60, &[("r1", None)], &[("gnd", Some("d")), ("r1", None)]),
    ]
}

/// A put, a key's put and a key's deletion alone, each at a tick of its own: found by tick before the first, between
/// two, at one and past the last, for the plain track and for a key.
#[test]
fn single_puts_read_back_by_tick() {
    let mut s = Store::plain(PieceTapes::Each);
    let (t, parts) = (s.t, s.t.keyed[0]);
    assert!(s.chain.put(&s.defs, t.record, 10, b"one").unwrap());
    assert!(s.chain.put_key(&s.defs, parts, 10, b"r1", b"10k").unwrap());
    assert!(s.chain.put(&s.defs, t.record, 20, b"two").unwrap());
    assert!(s.chain.put_key(&s.defs, parts, 20, b"r1", b"22k").unwrap());
    assert!(s.chain.delete_key(&s.defs, parts, 30, b"r1").unwrap());
    let bytes = s.close().remove(0);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let ticks = [i64::MIN, 0, 9, 10, 15, 20, 29, 30, 31, i64::MAX];
    let records = ticks.map(|n| record_at_tick(&r, 0, t, n));
    let one = Some(b"one".to_vec());
    let two = Some(b"two".to_vec());
    let none = || None;
    assert_eq!(
        records,
        [
            none(),
            none(),
            none(),
            one.clone(),
            one,
            two.clone(),
            two.clone(),
            two.clone(),
            two.clone(),
            two
        ]
    );
    let values = ticks.map(|n| key_at_tick(&r, 0, parts, b"r1", n));
    let (a, b) = (Some(b"10k".to_vec()), Some(b"22k".to_vec()));
    let want = [
        none(),
        none(),
        none(),
        a.clone(),
        a,
        b.clone(),
        b,
        none(),
        none(),
        none(),
    ];
    assert_eq!(values, want.map(|v| (v, true)));
    // a deletion is a record at its tick, not the lack of one
    let gone = r.state_at_tick(0, key_slot(parts, b"r1"), 30).unwrap();
    assert_eq!(gone.item.unwrap().at.unwrap().ticks, 30);
    let history = r.key_history(0, parts, b"r1", u64::MAX).unwrap();
    assert_eq!(history.items.len(), 3);
}

/// Groups over the plain and both keyed tracks, in one piece and with a cut before each edit in turn: every lookup in
/// every piece agrees with the model, with a tape per piece and with one for all.
#[test]
fn groups_read_back_in_every_piece() {
    let edits = six();
    for per in BOTH {
        for cut in 0..edits.len() {
            let mut s = Store::plain(per);
            for (n, e) in edits.iter().enumerate() {
                if n == cut && n > 0 {
                    s.cut();
                }
                assert!(s.edit(e).iter().all(|w| *w), "edit {n} writes whole");
            }
            let t = s.t;
            let tapes = s.close();
            let pieces: usize = tapes
                .iter()
                .map(|b| TapeReader::open(&b[..]).unwrap().pieces().len())
                .sum();
            assert_eq!(pieces, 1 + usize::from(cut > 0));
            let compared = check(&tapes, t, &edits, true, &format!("{per:?}, cut {cut}"));
            assert!(compared > 100, "{compared}");
        }
    }
}

/// A key or an item in force close behind is not written again at a later tick, alone or in a group whose other puts
/// write, and stays in force from its first tick. Past 4 KiB more a use writes its copy, at the tick of the use, and an
/// item put alone gets its copy without one, at its own tick; no copy changes a lookup.
#[test]
fn an_item_in_force_is_not_written_again_but_copied() {
    let mut s = Store::plain(PieceTapes::Each);
    let (t, parts) = (s.t, s.t.keyed[0]);
    let mut edits = vec![Edit::new(1, &[("r1", Some("10k"))], &[("gnd", Some("a"))])];
    assert_eq!(s.edit(&edits[0]), [true; 3]);
    let len = s.len();
    assert!(!s.chain.put(&s.defs, t.record, 2, b"edit 1").unwrap());
    assert!(!s.chain.put_key(&s.defs, parts, 2, b"r1", b"10k").unwrap());
    assert_eq!(s.len(), len, "nothing written");
    let same = Edit::new(2, &[("r1", Some("10k"))], &[("gnd", Some("a"))]);
    assert_eq!(s.edit(&same), [true, false, false]);
    edits.push(same);
    let long = "x".repeat(3000);
    let mut fill = |s: &mut Store, tick: i64| {
        let e = Edit::new(tick, &[("long", Some(&format!("{long}{tick}")))], &[]);
        assert_eq!(s.edit(&e), [true; 2]);
        edits.push(e);
    };
    fill(&mut s, 3);
    fill(&mut s, 4);
    let again = Edit::new(5, &[("r1", Some("10k"))], &[("gnd", Some("a"))]);
    assert_eq!(s.edit(&again), [true; 3], "the copies come at a use");
    edits.push(again);
    // an edit's record put alone, then keys alone past 4 KiB
    let alone = Edit::new(6, &[], &[]);
    assert!(s.chain.put(&s.defs, t.record, 6, &alone.record).unwrap());
    edits.push(alone);
    for (key, value) in [(&b"p"[..], &long), (b"q", &long), (b"r", &long)] {
        let put = s.chain.put_key(&s.defs, parts, 6, key, value.as_bytes());
        assert!(put.unwrap());
        let change = (key.to_vec(), Some(value.as_bytes().to_vec()));
        edits.last_mut().unwrap().changes[0].push(change);
    }
    let tapes = s.close();
    let r = TapeReader::open(&tapes[0][..]).unwrap();
    for (track, key) in [(parts, &b"r1"[..]), (t.keyed[1], b"gnd")] {
        let entries = r.key_entries(0, track, key).unwrap();
        let ticks: Vec<i64> = entries.iter().map(|(_, s)| s.ticks).collect();
        assert_eq!(ticks, [1, 5], "{}", key.escape_ascii());
        assert_eq!(entries[0].1.hash, entries[1].1.hash);
    }
    let sixth = r.state_entries_in(0, t.record, 6..=6).unwrap();
    assert_eq!(sixth.len(), 2, "the record and its first copy");
    check(&tapes, t, &edits, true, "copies");
}

/// A cut carries every live key at the tick of its last change and no deleted one, so the new piece read alone knows
/// when each was put.
#[test]
fn a_cut_carries_the_live_keys_with_their_ticks() {
    let edits = six();
    for per in BOTH {
        let mut s = Store::plain(per);
        for e in &edits[..4] {
            s.edit(e);
        }
        s.cut();
        s.edit(&edits[4]);
        let t = s.t;
        let tapes = s.close();
        check(&tapes, t, &edits[..5], true, "carried");
        let r = TapeReader::open(&tapes.last().unwrap()[..]).unwrap();
        let i = r.pieces().len() - 1;
        let ticks = |track, key: &[u8]| -> Vec<i64> {
            let entries = r.key_entries(i, track, key).unwrap();
            entries.iter().map(|(_, s)| s.ticks).collect()
        };
        assert_eq!(ticks(t.keyed[0], b"r1"), [20], "{per:?}");
        assert_eq!(ticks(t.keyed[0], b"c1"), [30], "{per:?}");
        assert_eq!(
            ticks(t.keyed[0], b"r2"),
            [50],
            "{per:?}: deleted before the cut"
        );
        assert_eq!(ticks(t.keyed[1], b"gnd"), [0i64; 0], "{per:?}: deleted");
        assert_eq!(ticks(t.keyed[1], b"vcc"), [20, 50], "{per:?}");
        let held: Vec<i64> = edits_in(&r, i, t).into_keys().collect();
        assert_eq!(held, [40, 50], "{per:?}: the last edit carried");
    }
}

/// A close and a resume before each edit in turn, with a cut after the third.
#[test]
fn a_store_resumed_after_a_close_goes_on() {
    let edits = six();
    for per in BOTH {
        for at in 1..edits.len() {
            let mut s = Store::plain(per);
            for (n, e) in edits.iter().enumerate() {
                if n == 3 {
                    s.cut();
                }
                if n == at {
                    s = s.close_and_resume();
                }
                s.edit(e);
            }
            let t = s.t;
            check(
                &s.close(),
                t,
                &edits,
                true,
                &format!("{per:?}, closed at {at}"),
            );
        }
    }
}

/// A chain of the first five edits of [six], cut after the third, left unclosed. Where its last piece starts in the
/// last tape, and the tape's length before and after each edit of that piece.
fn unclosed(per: PieceTapes) -> (Store, usize, Vec<(usize, usize)>) {
    let edits = six();
    let mut s = Store::plain(per);
    for e in &edits[..3] {
        s.edit(e);
    }
    s.cut();
    let mut spans = vec![];
    for e in &edits[3..5] {
        let from = s.len();
        s.edit(e);
        spans.push((from, s.len()));
    }
    let tapes = tapes(&s.mem);
    let r = TapeReader::open(&tapes.last().unwrap()[..]).unwrap();
    let start = r.pieces().last().unwrap().start as usize;
    (s, start, spans)
}

/// A crash at every block's end in the piece after a cut and inside every block, its head's, its carry's and its
/// groups': a reader sees each edit whole or not at all, before the resume and after it, and the edits put again go
/// on as if there had been no crash.
#[test]
fn a_crash_drops_a_torn_edit_whole() {
    let edits = six();
    for per in BOTH {
        let (s, start, spans) = unclosed(per);
        let tape = tapes(&s.mem).pop().unwrap();
        let mut points: Vec<usize> = boundaries(&tape[start..])
            .into_iter()
            .flat_map(|b| [b, b + 1, b + 33].map(|p| start + p))
            .filter(|p| *p <= tape.len())
            .collect();
        points.dedup();
        let (mut in_carry, mut in_group) = (0, 0);
        for p in points {
            let what = format!("{per:?}, crash at {p}");
            let torn = unclosed(per).0.crash(p);
            let t = torn.t;
            // the edits whose blocks all lie before the crash
            let kept = 3 + spans.iter().filter(|(_, end)| *end <= p).count();
            in_carry += usize::from(p < spans[0].1);
            in_group += usize::from(spans[1].0 < p && p < spans[1].1);
            let left = tapes(&torn.mem);
            assert_eq!(newest(&left, t), Some(edits[kept - 1].tick), "{what}");
            check(&left, t, &edits[..kept], false, &what);
            let mut s = torn.resume();
            for e in &edits[kept..] {
                s.edit(e);
            }
            check(&s.close(), t, &edits, true, &what);
        }
        assert!(
            in_carry > 6,
            "{per:?}: {in_carry} crashes before the carry's end"
        );
        assert!(in_group > 3, "{per:?}: {in_group} crashes inside a group");
    }
}

/// Define the store's tracks on a mux.
fn define_on(mux: &TapeMux<MemPieces>) -> Tracks {
    let clock = mux.define_clock(rows()).unwrap();
    let [record, a, b] = specs(clock, StatePolicy::DEFAULT).map(|s| mux.define_track(s).unwrap());
    Tracks {
        record,
        keyed: [a, b],
    }
}

/// The same edits through a mux: after a sync a reader sees every edit sent, a cut carries the keys, and a chain
/// copied with its last group torn resumes in a mux without that group.
#[test]
fn a_mux_puts_edits_as_a_chain_does() {
    let edits = six();
    for per in BOTH {
        let mem = MemPieces::new();
        let mux = TapeMux::create(
            mem.clone(),
            OWNER,
            0,
            &[],
            options(per),
            MuxOptions::default(),
        )
        .unwrap();
        let t = define_on(&mux);
        let group = mux.group(&[t.record, t.keyed[0], t.keyed[1]]).unwrap();
        for (n, e) in edits[..5].iter().enumerate() {
            if n == 3 {
                mux.cut().unwrap();
            }
            group.put_group(&e.puts(t)).unwrap();
            group.sync().unwrap();
            let now = tapes(&mem);
            assert_eq!(newest(&now, t), Some(e.tick), "{per:?}: synced");
            check(
                &now,
                t,
                &edits[..=n],
                false,
                &format!("{per:?}, synced {n}"),
            );
        }
        let copy = MemPieces::new();
        let mut now = tapes(&mem);
        now.last_mut().unwrap().pop();
        for (k, bytes) in now.iter().enumerate() {
            let mut sink = copy.create_whole(&(k as u64)).unwrap();
            sink.write_all(bytes).unwrap();
        }
        group.put_group(&edits[5].puts(t)).unwrap();
        mux.close().unwrap();
        check(&tapes(&mem), t, &edits, true, &format!("{per:?}, mux"));

        let (mux, _) =
            TapeMux::resume(copy.clone(), OWNER, 0, options(per), MuxOptions::default()).unwrap();
        assert_eq!(define_on(&mux), t);
        assert_eq!(newest(&tapes(&copy), t), Some(edits[3].tick), "{per:?}");
        let group = mux.group(&[t.record, t.keyed[0], t.keyed[1]]).unwrap();
        for e in &edits[4..] {
            group.put_group(&e.puts(t)).unwrap();
        }
        group.sync().unwrap();
        mux.close().unwrap();
        check(
            &tapes(&copy),
            t,
            &edits,
            true,
            &format!("{per:?}, resumed mux"),
        );
    }
}

/// A random edit `tick` over a few keys: some changed, some put again as they are, some deleted, live or not.
fn random_edit(rng: &mut Rng, tick: i64, now: &State) -> Edit {
    let mut changes = [vec![], vec![]];
    for (keys, changes) in now.keys.iter().zip(&mut changes) {
        for n in 0..8u64 {
            let key = format!("k{n}").into_bytes();
            let value = match rng.below(10) {
                0 | 1 => {
                    Some(format!("{tick}-{}", "v".repeat(rng.below(200) as usize)).into_bytes())
                }
                2 => match keys.get(&key) {
                    Some(v) => Some(v.clone()),
                    None => continue,
                },
                3 => None,
                _ => continue,
            };
            changes.push((key, value));
        }
    }
    Edit {
        tick,
        record: format!("edit {tick}").into_bytes(),
        changes,
    }
}

/// How often the model test came by what it is about.
#[derive(Debug, Default)]
struct Reached {
    cuts: usize,
    closes: usize,
    dropped: usize,
    passed_over: usize,
    compared: usize,
    bare: usize,
}

/// One run of the model test: 60 steps of edits, cuts, closes and crashes by `seed`, checked after each crash and at
/// the end.
fn random_run(seed: u64, reached: &mut Reached) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let mut o = options(BOTH[(seed % 2) as usize]);
    let mut policy = StatePolicy::DEFAULT;
    if seed % 4 < 2 {
        // short distances: items copied and written again within a piece, and pieces cut by their bytes
        policy.near = exact_units::Bytes::new(4096);
        o.writer.near.copy_first = exact_units::Bytes::new(512);
        o.writer.near.copy_spacing = exact_units::Bytes::new(1024);
        o.cut.bytes = exact_units::Bytes::new(12 << 10);
    }
    if seed.is_multiple_of(3) {
        o.writer.index.bytes = exact_units::Bytes::new(1024);
    }
    let mut s = Store::create(o, policy);
    let t = s.t;
    let mut edits: Vec<Edit> = vec![];
    let mut tick = 0;
    for step in 0..60 {
        let what = format!("seed {seed}, step {step}");
        match rng.below(12) {
            0 if !edits.is_empty() => {
                s.cut();
                reached.cuts += 1;
            }
            1 if !edits.is_empty() => {
                s = s.close_and_resume();
                reached.closes += 1;
            }
            2 if edits.len() > 1 => {
                let tape = tapes(&s.mem).pop().unwrap();
                let r = TapeReader::open(&tape[..]).unwrap();
                let (i, start) = (
                    r.pieces().len() - 1,
                    r.pieces().last().unwrap().start as usize,
                );
                // the first piece keeps its head: a chain of nothing is not resumed
                let from = if i == 0 && tapes(&s.mem).len() == 1 {
                    boundaries(&tape)[1]
                } else {
                    start
                };
                let torn = s.crash(from + rng.below((tape.len() - from + 1) as u64) as usize);
                let left = tapes(&torn.mem);
                let last = newest(&left, t).unwrap_or(i64::MIN);
                let had = edits.len();
                edits.retain(|e| e.tick <= last);
                assert!(edits.last().is_none_or(|e| e.tick == last), "{what}");
                reached.dropped += usize::from(edits.len() < had);
                reached.compared += check(&left, t, &edits, false, &what);
                s = torn.resume();
                tick = edits.last().map_or(0, |e| e.tick);
            }
            _ => {
                tick += 1 + rng.below(3) as i64;
                let now = in_force(&edits, i64::MAX);
                let e = random_edit(&mut rng, tick, &now);
                let wrote = s.edit(&e);
                assert!(wrote[0], "{what}: the record is new");
                let named = e.changes.iter().zip(&now.keys);
                let named =
                    named.flat_map(|(c, keys)| c.iter().map(move |(k, v)| (keys.get(k), v)));
                for (wrote, (was, is)) in wrote[1..].iter().zip(named) {
                    assert!(*wrote || was == is.as_ref(), "{what}: a change not written");
                    reached.passed_over += usize::from(!wrote);
                }
                edits.push(e);
            }
        }
    }
    if !edits.is_empty() {
        let what = format!("seed {seed}, closed");
        let done = compare(&s.close(), t, &edits, true, &what);
        reached.compared += done.lookups;
        reached.bare += done.bare;
    }
}

/// Random edits, cuts, closes and crashes at any byte of the last piece, with a tape per piece and one for all, long
/// and short distances: every lookup in every piece agrees with the naive model.
#[test]
fn random_edits_match_a_model() {
    let mut reached = Reached::default();
    for seed in 1..=32 {
        random_run(seed, &mut reached);
    }
    assert!(reached.cuts > 100, "{reached:?}");
    assert!(reached.closes > 100, "{reached:?}");
    assert!(reached.dropped > 50, "{reached:?}");
    assert!(
        reached.bare < 40,
        "{reached:?}: most pieces have their carry"
    );
    assert!(reached.passed_over > 100, "{reached:?}");
    assert!(reached.compared > 100_000, "{reached:?}");
}
