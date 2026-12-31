//! State and keyed state tracks against a naive model, over random sequences of puts, groups, removals, crashes at any
//! byte, resumes, cuts, closes and reopenings, on a clock that counts places in an order (TRACK-5, TRACK-8, TRACK-18).
//!
//! The model is the list of edits that a crash didn't take. After each step a reader of every piece has to give, at
//! every tick, what the model gives: by tick, the live keys, the newest state, and the records read block by block
//! without the index. The newest piece read alone has to give the newest state too, its keys whole. Values come from a
//! small set, so a key often goes back to a value it had before.
//!
//! A failing sequence is shrunk to a short one, which the panic names. `STATE_MODEL_RUNS=5000` makes a longer run,
//! `STATE_MODEL_SEED=17` starts at another seed.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use exact_units::Bytes;
use ww_tape::{
    Block, ChainOptions, Definitions, FLAG_WITH_NEXT, GroupPut, KeyId, KeyedItem, MemPieces,
    OwnerId, PieceChain, PieceTapes, Slot, StatePolicy, TapeReader, TapeSink, TrackNum,
    TrackRepeat, TrackSpec,
};
use ww_tape_mux::{MuxOptions, TapeMux};

use crate::keyed_carry::boundaries;
use crate::order_clock::{column, options, rows, tapes};
use crate::reclose::Rng;

const OWNER: OwnerId = OwnerId([0x5e; 32]);
/// Runs of the test in a plain test run.
const RUNS: u64 = 400;
/// The parts the seeds are split into, a test each.
const PARTS: u64 = 8;
/// Steps of a run.
const STEPS: usize = 24;
const KEYS: u8 = 4;

/// One put of an edit: a plain state track's item, or a key's value or removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Put {
    Plain(u8),
    Key {
        track: u8,
        key: u8,
        value: Option<u8>,
    },
}

/// One step of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    /// The edit's record and its puts in one group.
    Group(Vec<Put>),
    /// One put alone, without a record.
    Single(Put),
    Cut,
    /// Close, then resume.
    Reopen,
    /// Drop the writer with this many of 65,536 parts of the last piece kept, then resume.
    Crash(u16),
}

/// How a run writes.
#[derive(Clone, Copy, Debug)]
struct Setup {
    tapes: PieceTapes,
    /// Copies, checkpoints and automatic cuts after few bytes
    short: bool,
    mux: bool,
}

const WHOLE: u16 = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tracks {
    record: TrackNum,
    plain: TrackNum,
    keyed: [TrackNum; 2],
}

fn policy(setup: Setup) -> StatePolicy {
    StatePolicy {
        near: if setup.short {
            Bytes::new(2048)
        } else {
            StatePolicy::DEFAULT.near
        },
        ..StatePolicy::DEFAULT
    }
}

fn specs(clock: ww_tape::ClockNum, policy: StatePolicy) -> [TrackSpec<'static>; 4] {
    let of = |name, repeat| TrackSpec {
        repeat,
        ..column(clock, name, None)
    };
    [
        of("edits", TrackRepeat::State(policy)),
        of("title", TrackRepeat::State(policy)),
        of("parts", TrackRepeat::Keyed(policy)),
        of("nets", TrackRepeat::Keyed(policy)),
    ]
}

fn chain_options(setup: Setup) -> ChainOptions {
    let mut o = options(setup.tapes);
    if setup.short {
        o.writer.near.copy_first = Bytes::new(256);
        o.writer.near.copy_spacing = Bytes::new(512);
        o.writer.index.bytes = Bytes::new(1024);
        o.cut.bytes = Bytes::new(16 << 10);
    }
    o
}

fn define(defs: &mut Definitions, setup: Setup) -> Tracks {
    let clock = defs.define_clock(rows()).unwrap();
    let [record, plain, a, b] = specs(clock, policy(setup)).map(|s| defs.define_track(s).unwrap());
    Tracks {
        record,
        plain,
        keyed: [a, b],
    }
}

fn key_name(key: u8) -> Vec<u8> {
    format!("k{key}").into_bytes()
}

/// Value `n` of a key or item: a byte, some hundred, or enough that a carry takes several blocks.
fn value(n: u8) -> Vec<u8> {
    let len = [300, 1, 3000, 1][usize::from(n)];
    vec![b'a' + n; len]
}

/// A value of every slot, by the slot.
type State = BTreeMap<Slot, Vec<u8>>;

fn key_slot(track: TrackNum, key: u8) -> Slot {
    Slot::Keyed {
        track,
        key: KeyId::of(&key_name(key)).unwrap(),
    }
}

fn slot_of(t: Tracks, put: Put) -> Slot {
    match put {
        Put::Plain(_) => Slot::State { track: t.plain },
        Put::Key { track, key, .. } => key_slot(t.keyed[usize::from(track)], key),
    }
}

/// What an edit changes, by slot, None for a removal.
#[derive(Clone, Debug)]
struct Edit {
    tick: i64,
    changes: Vec<(Slot, Option<Vec<u8>>)>,
    /// The tape and its length before and after the edit
    from: (usize, usize),
    to: (usize, usize),
}

fn in_force(edits: &[Edit], tick: i64) -> State {
    let mut s = State::new();
    for (slot, v) in edits
        .iter()
        .filter(|e| e.tick <= tick)
        .flat_map(|e| &e.changes)
    {
        match v {
            Some(v) => s.insert(*slot, v.clone()),
            None => s.remove(slot),
        };
    }
    s
}

/// The writer of a run: a chain, or a mux over one.
enum Writer {
    Chain(Box<(PieceChain<MemPieces>, Definitions)>),
    Mux(TapeMux<MemPieces>, ww_tape_mux::GroupHandle<MemPieces>),
}

struct Run {
    setup: Setup,
    mem: MemPieces,
    w: Option<Writer>,
    t: Tracks,
    tick: i64,
    edits: Vec<Edit>,
}

/// The value the item of `slot` holds: a keyed item's value, None for a deletion.
fn value_in(slot: Slot, item: &[u8]) -> Option<Vec<u8>> {
    match slot {
        Slot::Keyed { .. } => KeyedItem::read(item).unwrap().value.map(<[u8]>::to_vec),
        _ => Some(item.to_vec()),
    }
}

/// The pieces of `tapes`: each reader with its pieces' starts, oldest first.
fn readers(tapes: &[Vec<u8>]) -> Vec<TapeReader<&[u8]>> {
    tapes
        .iter()
        .map(|b| TapeReader::open(&b[..]))
        .map_while(Result::ok)
        .collect()
}

/// The value of `slot` in force at `tick` over the chain: from the newest piece back, the first that holds a record as
/// old. A piece that misses something without damage is a fault, unless its carry was torn.
fn at_tick(
    readers: &[TapeReader<&[u8]>],
    slot: Slot,
    tick: i64,
    torn_end: bool,
) -> Option<Vec<u8>> {
    let last = readers.len() - 1;
    for (n, r) in readers.iter().enumerate().rev() {
        for i in (0..r.pieces().len()).rev() {
            let p = &r.pieces()[i];
            let found = r.state_at_tick(i, slot, tick).unwrap();
            let ends = torn_end && n == last && i + 1 == r.pieces().len();
            let gap = found
                .uncovered
                .iter()
                .any(|g| !ends || g.start < p.end - p.start);
            assert!(
                found.lost.is_empty() && !gap && !found.spent,
                "tape {n} piece {i}, {slot:?} at tick {tick}: {found:?}"
            );
            if let Some(item) = found.item {
                assert!(item.at.unwrap().ticks <= tick);
                return value_in(slot, &item.item);
            }
        }
    }
    None
}

/// The state of piece `i` read block by block without its index: every record in the order of the file.
fn scanned(r: &TapeReader<&[u8]>, i: usize) -> State {
    let p = &r.pieces()[i];
    let bytes = &r.source()[p.start as usize..p.end as usize];
    let mut out = State::new();
    for pair in boundaries(bytes).windows(2) {
        let Ok(b) = Block::read(&bytes[pair[0]..pair[1]]) else {
            continue;
        };
        for e in ww_tape::index::IndexEntry::all_of_block(pair[0] as u64, &b) {
            let Some(s) = e.state().filter(|s| !s.slot.is_definition()) else {
                continue;
            };
            let item = r.state_at(i, s.slot, pair[0] as u64 + 1).unwrap();
            let item = item.item.expect("a record listed reads").item;
            match value_in(s.slot, &item) {
                Some(v) => out.insert(s.slot, v),
                None => out.remove(&s.slot),
            };
        }
    }
    out
}

impl Run {
    fn new(setup: Setup) -> Self {
        let mem = MemPieces::new();
        let mut run = Self {
            setup,
            mem: mem.clone(),
            w: None,
            t: Tracks {
                record: TrackNum::new(1),
                plain: TrackNum::new(1),
                keyed: [TrackNum::new(1); 2],
            },
            tick: 0,
            edits: vec![],
        };
        let o = chain_options(setup);
        if setup.mux {
            let mux = TapeMux::create(mem, OWNER, 0, &[], o, MuxOptions::default()).unwrap();
            run.take_mux(mux);
        } else {
            let chain = PieceChain::create_on(mem, OWNER, 0, &[], o).unwrap();
            let mut defs = Definitions::new();
            run.t = define(&mut defs, setup);
            run.w = Some(Writer::Chain(Box::new((chain, defs))));
        }
        run
    }

    fn take_mux(&mut self, mux: TapeMux<MemPieces>) {
        let clock = mux.define_clock(rows()).unwrap();
        let [record, plain, a, b] =
            specs(clock, policy(self.setup)).map(|s| mux.define_track(s).unwrap());
        self.t = Tracks {
            record,
            plain,
            keyed: [a, b],
        };
        let group = mux.group(&[record, plain, a, b]).unwrap();
        self.w = Some(Writer::Mux(mux, group));
    }

    fn resume(&mut self) {
        let o = chain_options(self.setup);
        let had = self.t;
        if self.setup.mux {
            let (mux, _) =
                TapeMux::resume(self.mem.clone(), OWNER, 0, o, MuxOptions::default()).unwrap();
            self.take_mux(mux);
        } else {
            let (chain, resumed) = PieceChain::resume_on(self.mem.clone(), OWNER, 0, o).unwrap();
            let mut defs = Definitions::with_numbers(resumed.numbers);
            self.t = define(&mut defs, self.setup);
            self.w = Some(Writer::Chain(Box::new((chain, defs))));
        }
        assert_eq!(self.t, had, "the tracks keep their numbers");
    }

    /// The last tape and its length.
    fn end(&self) -> (usize, usize) {
        let all = tapes(&self.mem);
        (all.len() - 1, all.last().unwrap().len())
    }

    fn put(&mut self, puts: &[Put], record: bool) {
        self.tick += 1;
        let (tick, t) = (self.tick, self.t);
        let from = self.end();
        let text = format!("edit {tick}").into_bytes();
        let own: Vec<(Put, Vec<u8>, Vec<u8>)> = puts
            .iter()
            .map(|p| match p {
                Put::Plain(v) => (*p, vec![], value(*v)),
                Put::Key { key, value: v, .. } => {
                    (*p, key_name(*key), v.map(value).unwrap_or_default())
                }
            })
            .collect();
        let mut group = vec![];
        if record {
            group.push(GroupPut::state(t.record, tick, &text));
        }
        group.extend(own.iter().map(|(p, k, v)| match p {
            Put::Plain(_) => GroupPut::state(t.plain, tick, v),
            Put::Key { track, value, .. } => {
                let track = t.keyed[usize::from(*track)];
                match value {
                    Some(_) => GroupPut::key(track, tick, k, v),
                    None => GroupPut::delete_key(track, tick, k),
                }
            }
        }));
        match self.w.as_mut().unwrap() {
            Writer::Mux(_, handle) => {
                handle.put_group(&group).unwrap();
                handle.sync().unwrap();
            }
            Writer::Chain(writer) if record => {
                let (chain, defs) = &mut **writer;
                chain.put_group(defs, &group).unwrap();
            }
            Writer::Chain(writer) => {
                let (chain, defs) = &mut **writer;
                let (p, k, v) = &own[0];
                match p {
                    Put::Plain(_) => chain.put(defs, t.plain, tick, v).unwrap(),
                    Put::Key { track, value, .. } => {
                        let track = t.keyed[usize::from(*track)];
                        match value {
                            Some(_) => chain.put_key(defs, track, tick, k, v).unwrap(),
                            None => chain.delete_key(defs, track, tick, k).unwrap(),
                        }
                    }
                };
            }
        }
        let mut changes: Vec<_> = own
            .into_iter()
            .map(|(p, _, v)| {
                let gone = matches!(p, Put::Key { value: None, .. });
                (slot_of(t, p), (!gone).then_some(v))
            })
            .collect();
        if record {
            changes.push((Slot::State { track: t.record }, Some(text)));
        }
        let to = self.end();
        self.edits.push(Edit {
            tick,
            changes,
            from,
            to,
        });
    }

    /// Where each piece starts: its tape and its place there.
    fn pieces(&self) -> Vec<(usize, u64)> {
        let all = tapes(&self.mem);
        let of = |(n, r): (usize, &TapeReader<&[u8]>)| {
            r.pieces().iter().map(|p| (n, p.start)).collect::<Vec<_>>()
        };
        readers(&all).iter().enumerate().flat_map(of).collect()
    }

    fn act(&mut self, act: &Act) {
        match act {
            Act::Group(puts) => self.put(puts, true),
            Act::Single(put) => self.put(&[*put], false),
            Act::Cut => match self.w.as_mut().unwrap() {
                Writer::Mux(mux, _) => {
                    mux.cut().unwrap();
                }
                Writer::Chain(writer) => {
                    let (chain, defs) = &mut **writer;
                    chain.cut_now(defs).unwrap();
                }
            },
            Act::Reopen => {
                match self.w.take().unwrap() {
                    Writer::Mux(mux, _group) => {
                        mux.close().unwrap();
                    }
                    Writer::Chain(writer) => {
                        let (chain, _) = *writer;
                        chain.close().unwrap();
                    }
                }
                self.check(false);
                self.resume();
            }
            Act::Crash(part) => self.crash(*part),
        }
    }

    fn crash(&mut self, part: u16) {
        let (tape, len) = self.end();
        let Some(&(at, start)) = self.pieces().last() else {
            return;
        };
        let all = tapes(&self.mem);
        // the first piece keeps its head: a chain of nothing is not resumed
        let from = if self.pieces().len() == 1 {
            boundaries(&all[0])[1]
        } else if at == tape {
            start as usize
        } else {
            0
        };
        let to = from + (len - from) * usize::from(part) / usize::from(WHOLE);
        // the bytes a dropped writer leaves are copied first: a mux ends its thread by closing
        let mem = MemPieces::new();
        for (n, bytes) in all.iter().enumerate() {
            let mut sink = mem.create_whole(&(n as u64)).unwrap();
            let end = if n == tape { to } else { bytes.len() };
            sink.write_all(&bytes[..end]).unwrap();
        }
        // the closed pieces of a tape each are marked closed
        self.w = None;
        self.mem = mem;
        // a checkpoint may follow the edit's last block: an edit the crash falls into is there when it reads
        let all = tapes(&self.mem);
        let there = readers(&all);
        self.edits.retain(|e| {
            if e.to <= (tape, to) {
                return true;
            }
            e.from < (tape, to) && {
                // each put writes its record at the tick, unless its value was in force close behind
                e.changes.iter().any(|(slot, _)| {
                    there.iter().any(|r| {
                        (0..r.pieces().len()).any(|i| {
                            let f = r.state_at_tick(i, *slot, e.tick).unwrap();
                            f.item.is_some_and(|s| s.at.unwrap().ticks == e.tick)
                        })
                    })
                })
            }
        });
        self.check(true);
        self.resume();
    }

    /// Compare every read with the model. `torn_end`: the last piece may end in torn bytes.
    fn check(&self, torn_end: bool) {
        let all = tapes(&self.mem);
        let there = readers(&all);
        let t = self.t;
        let mut slots = vec![
            Slot::State { track: t.record },
            Slot::State { track: t.plain },
        ];
        slots.extend(
            t.keyed
                .iter()
                .flat_map(|n| (0..KEYS).map(|k| key_slot(*n, k))),
        );
        let newest = self.edits.last().map_or(0, |e| e.tick);
        for tick in (0..=newest).chain([i64::MAX]) {
            let want = in_force(&self.edits, tick);
            for slot in &slots {
                let got = at_tick(&there, *slot, tick, torn_end);
                assert_eq!(got.as_ref(), want.get(slot), "{slot:?} at tick {tick}");
            }
        }
        if torn_end {
            return;
        }
        // the newest piece alone: every slot in force, by the index and block by block
        let r = there.last().unwrap();
        let i = r.pieces().len() - 1;
        let want = in_force(&self.edits, i64::MAX);
        let piece = &r.pieces()[i];
        // the carry of a cut belongs with the first put after it: until then the newest state is the piece's before
        let bytes = &all[there.len() - 1][piece.start as usize..];
        let waits = boundaries(bytes).windows(2).skip(1).all(|pair| {
            let b = Block::read(&bytes[pair[0]..pair[1]]).unwrap();
            b.flags & FLAG_WITH_NEXT != 0
        });
        if waits {
            return;
        }
        let end = piece.end - piece.start;
        let mut got = State::new();
        for track in [t.record, t.plain] {
            let slot = Slot::State { track };
            let found = r.state_at(i, slot, end).unwrap();
            assert!(found.is_whole(), "{slot:?}: {found:?}");
            got.extend(found.item.map(|s| (slot, s.item)));
        }
        for track in t.keyed {
            let found = r.keys_at(i, track, b"", end).unwrap();
            assert!(found.is_whole(), "the keys of {track:?}: {found:?}");
            for (k, s) in &found.items {
                let slot = Slot::Keyed {
                    track,
                    key: KeyId::of(k).unwrap(),
                };
                got.insert(slot, value_in(slot, &s.item).unwrap());
            }
        }
        assert_eq!(got, want, "the newest piece, by its index");
        assert_eq!(scanned(r, i), want, "the newest piece, block by block");
    }
}

fn random_put(rng: &mut Rng) -> Put {
    if rng.below(5) == 0 {
        return Put::Plain(rng.below(4) as u8);
    }
    Put::Key {
        track: rng.below(2) as u8,
        key: rng.below(u64::from(KEYS)) as u8,
        value: (rng.below(4) > 0).then(|| rng.below(4) as u8),
    }
}

fn random_act(rng: &mut Rng) -> Act {
    match rng.below(12) {
        0..=4 => {
            let mut puts: Vec<Put> = vec![];
            for _ in 0..rng.below(5) {
                let p = random_put(rng);
                let same = |q: &Put| match (q, &p) {
                    (Put::Plain(_), Put::Plain(_)) => true,
                    (
                        Put::Key {
                            track: a, key: b, ..
                        },
                        Put::Key {
                            track: c, key: d, ..
                        },
                    ) => (a, b) == (c, d),
                    _ => false,
                };
                if !puts.iter().any(same) {
                    puts.push(p);
                }
            }
            Act::Group(puts)
        }
        5 | 6 => Act::Single(random_put(rng)),
        7 | 8 => Act::Cut,
        9 => Act::Reopen,
        10 => Act::Crash(WHOLE),
        _ => Act::Crash(rng.below(u64::from(WHOLE)) as u16),
    }
}

/// Run `acts` and compare after each: the first difference.
fn fails(setup: Setup, acts: &[Act]) -> Option<String> {
    let run = || {
        let mut run = Run::new(setup);
        // a chain closed once: the next resume reads what lies before the close by its index
        run.put(&[], true);
        run.act(&Act::Reopen);
        for act in acts {
            run.act(act);
            run.check(false);
        }
        run.act(&Act::Reopen);
    };
    let error = catch_unwind(AssertUnwindSafe(run)).err()?;
    let text = error.downcast_ref::<String>().cloned();
    Some(
        text.or_else(|| error.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default(),
    )
}

/// The shortest sequence found that still fails: steps taken out, then puts, then a crash made to keep every byte.
fn shrunk(setup: Setup, mut acts: Vec<Act>) -> Vec<Act> {
    let mut size = acts.len();
    while size > 0 {
        let mut at = 0;
        while at < acts.len() {
            let mut less = acts.clone();
            less.drain(at..(at + size).min(acts.len()));
            if fails(setup, &less).is_some() {
                acts = less;
            } else {
                at += size;
            }
        }
        size /= 2;
    }
    for i in 0..acts.len() {
        if matches!(acts[i], Act::Crash(_)) {
            let mut less = acts.clone();
            less[i] = Act::Crash(WHOLE);
            if fails(setup, &less).is_some() {
                acts = less;
            }
        }
        let mut at = 0;
        loop {
            let mut less = acts.clone();
            let Act::Group(puts) = &mut less[i] else {
                break;
            };
            if at >= puts.len() {
                break;
            }
            puts.remove(at);
            if fails(setup, &less).is_some() {
                acts = less;
            } else {
                at += 1;
            }
        }
    }
    acts
}

fn setup_of(seed: u64) -> Setup {
    Setup {
        tapes: if seed.is_multiple_of(2) {
            PieceTapes::One
        } else {
            PieceTapes::Each
        },
        short: seed / 2 % 2 == 1,
        mux: seed % PARTS >= 6,
    }
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |n| n.parse().expect("a number"))
}

/// The random runs whose seed is `part` modulo [PARTS], each checked after every step.
fn check_part(part: u64) {
    let first = number("STATE_MODEL_SEED", 1);
    let runs = number("STATE_MODEL_RUNS", RUNS);
    for seed in (first..first + runs).filter(|s| s % PARTS == part) {
        let setup = setup_of(seed);
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let acts: Vec<Act> = (0..STEPS).map(|_| random_act(&mut rng)).collect();
        if fails(setup, &acts).is_some() {
            let acts = shrunk(setup, acts);
            let why = fails(setup, &acts).unwrap();
            panic!("seed {seed}, {setup:?}: {acts:?}\n{why}");
        }
    }
}

/// A test per setup ([setup_of]), so they run side by side.
macro_rules! parts {
    ($($name:ident: $part:literal,)*) => {
        $(#[test]
        fn $name() {
            check_part($part);
        })*
    };
}

parts! {
    one_tape: 0,
    a_tape_each: 1,
    one_tape_short: 2,
    a_tape_each_short: 3,
    one_tape_again: 4,
    a_tape_each_again: 5,
    one_tape_short_mux: 6,
    a_tape_each_short_mux: 7,
}
