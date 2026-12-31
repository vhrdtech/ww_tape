//! Every key of a keyed track as of a tick ([ChainPieces]) against a naive model, over random chains: puts and deletions
//! alone or in groups, cuts, reopenings, crashes, then pieces removed and sectors lost (TRACK-19).
//!
//! The model is the list of records the writer says it wrote. An answer said whole has to be the model's at every
//! tick: [KeysAtTick::is_whole] on a clock that only rises and on one that goes back, and
//! [KeysAtTick::is_whole_if_rising] on the first. An answer over every piece, undamaged, has to be whole.
//!
//! `KEYS_TICK_RUNS=20000` makes a longer run, `KEYS_TICK_SEED=17` starts at another seed.

use std::collections::BTreeMap;

use exact_units::Bytes;
use ww_tape::reader::{ChainPieces, KeyPlace, KeysAtTick, Missing, MissingWhat, StaleKey};
use ww_tape::{
    ChainOptions, Definitions, GroupPut, ItemHash, KeyId, MemPieces, OwnerId, PieceChain,
    PieceTapes, StatePolicy, TapeReader, TapeSink, TrackId, TrackNum, TrackRepeat, TrackSpec,
};

use crate::order_clock::{column, options, rows, tapes};
use crate::reclose::Rng;

const OWNER: OwnerId = OwnerId([0x71; 32]);
const RUNS: u64 = 1200;
const PARTS: u64 = 4;
const STEPS: u64 = 26;
const KEYS: u64 = 5;
const SECTOR: usize = 512;

/// How a run writes.
#[derive(Clone, Copy, Debug)]
struct Setup {
    tapes: PieceTapes,
    /// Copies, checkpoints and automatic cuts after few bytes
    short: bool,
    /// The ticks only rise
    rising: bool,
}

/// A record written: its piece, and its value's hash or none for a deletion.
#[derive(Clone, Copy, Debug)]
struct Rec {
    piece: usize,
    key: KeyId,
    tick: i64,
    value: Option<ItemHash>,
    /// The last tape and its length after it
    to: (usize, usize),
}

struct Run {
    setup: Setup,
    mem: MemPieces,
    w: Option<(PieceChain<MemPieces>, Definitions)>,
    track: TrackNum,
    tick: i64,
    /// The next tick is a new one: a group takes one tick
    log: Vec<Rec>,
}

fn key_name(key: u64) -> Vec<u8> {
    format!("k{key}").into_bytes()
}

fn spec(clock: ww_tape::ClockNum, short: bool) -> TrackSpec<'static> {
    let policy = StatePolicy {
        near: if short {
            Bytes::new(2048)
        } else {
            StatePolicy::DEFAULT.near
        },
        ..StatePolicy::DEFAULT
    };
    TrackSpec {
        repeat: TrackRepeat::Keyed(policy),
        ..column(clock, "parts", None)
    }
}

fn track_id() -> TrackId {
    spec(ww_tape::ClockNum::new(1), false).key.id()
}

fn chain_options(setup: Setup) -> ChainOptions {
    let mut o = options(setup.tapes);
    if setup.short {
        o.writer.near.copy_first = Bytes::new(256);
        o.writer.near.copy_spacing = Bytes::new(512);
        o.writer.index.bytes = Bytes::new(1024);
        o.cut.bytes = Bytes::new(8 << 10);
    }
    o
}

fn define(defs: &mut Definitions, setup: Setup) -> TrackNum {
    let clock = defs.define_clock(rows()).unwrap();
    defs.define_track(spec(clock, setup.short)).unwrap()
}

/// Each tape's reader, those that open.
fn readers(tapes: &[Vec<u8>]) -> Vec<Option<TapeReader<&[u8]>>> {
    tapes
        .iter()
        .map(|b| TapeReader::open(&b[..]).ok())
        .collect()
}

/// The pieces of `there`: each one's tape, number in it and start.
fn listed(there: &[Option<TapeReader<&[u8]>>]) -> Vec<(usize, usize, u64)> {
    let mut out = vec![];
    for (n, r) in there.iter().enumerate() {
        let pieces = r.iter().flat_map(|r| r.pieces());
        out.extend(pieces.enumerate().map(|(i, p)| (n, i, p.start)));
    }
    out
}

impl Run {
    fn new(setup: Setup) -> Self {
        let mem = MemPieces::new();
        let o = chain_options(setup);
        let chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], o).unwrap();
        let mut defs = Definitions::new();
        let track = define(&mut defs, setup);
        Self {
            setup,
            mem,
            w: Some((chain, defs)),
            track,
            tick: 10,
            log: vec![],
        }
    }

    fn end(&self) -> (usize, usize) {
        let all = tapes(&self.mem);
        (all.len() - 1, all.last().unwrap().len())
    }

    fn resume(&mut self) {
        let o = chain_options(self.setup);
        let (chain, resumed) = PieceChain::resume_on(self.mem.clone(), OWNER, 0, o).unwrap();
        let mut defs = Definitions::with_numbers(resumed.numbers);
        assert_eq!(define(&mut defs, self.setup), self.track);
        self.w = Some((chain, defs));
    }

    fn put(&mut self, rng: &mut Rng) {
        self.tick = if self.setup.rising {
            self.tick + rng.below(3) as i64
        } else {
            (self.tick + rng.below(12) as i64 - 5).max(0)
        };
        let tick = self.tick;
        let single = rng.below(2) == 0;
        let mut puts: BTreeMap<u64, Option<Vec<u8>>> = BTreeMap::new();
        for _ in 0..if single { 1 } else { 1 + rng.below(4) } {
            let n = rng.below(4);
            let len = [300, 1, 2500, 1][n as usize];
            let value = (rng.below(4) > 0).then(|| vec![b'a' + n as u8; len]);
            puts.insert(rng.below(KEYS), value);
        }
        let own: Vec<(Vec<u8>, Option<Vec<u8>>)> =
            puts.into_iter().map(|(k, v)| (key_name(k), v)).collect();
        let (chain, defs) = self.w.as_mut().unwrap();
        let t = self.track;
        let wrote = if single {
            let (k, v) = &own[0];
            vec![match v {
                Some(v) => chain.put_key(defs, t, tick, k, v).unwrap(),
                None => chain.delete_key(defs, t, tick, k).unwrap(),
            }]
        } else {
            let group: Vec<GroupPut<'_>> = own
                .iter()
                .map(|(k, v)| match v {
                    Some(v) => GroupPut::key(t, tick, k, v),
                    None => GroupPut::delete_key(t, tick, k),
                })
                .collect();
            chain.put_group(defs, &group).unwrap()
        };
        let piece = listed(&readers(&tapes(&self.mem))).len() - 1;
        let to = self.end();
        for ((k, v), _) in own.iter().zip(wrote).filter(|(_, wrote)| *wrote) {
            let mut item = vec![];
            ww_tape::KeyedItem {
                key: k,
                value: v.as_deref(),
            }
            .encode_into(&mut item)
            .unwrap();
            self.log.push(Rec {
                piece,
                key: KeyId::of(k).unwrap(),
                tick,
                value: v.as_ref().map(|_| ItemHash::of(&item)),
                to,
            });
        }
    }

    /// Drop the writer, the last tape cut where a record of it ended, and resume.
    fn crash(&mut self, rng: &mut Rng) {
        let end = self.end();
        let ends: Vec<usize> = self
            .log
            .iter()
            .filter(|r| r.to.0 == end.0)
            .map(|r| r.to.1)
            .chain([end.1])
            .collect();
        let to = ends[rng.below(ends.len() as u64) as usize];
        let all = tapes(&self.mem);
        let mem = MemPieces::new();
        for (n, bytes) in all.iter().enumerate() {
            let mut sink = mem.create_whole(&(n as u64)).unwrap();
            let len = if n == end.0 { to } else { bytes.len() };
            sink.write_all(&bytes[..len]).unwrap();
        }
        self.w = None;
        self.mem = mem;
        self.log.retain(|r| r.to <= (end.0, to));
        self.resume();
    }

    fn step(&mut self, rng: &mut Rng) {
        match rng.below(12) {
            0..=7 => self.put(rng),
            8 | 9 => {
                let (chain, defs) = self.w.as_mut().unwrap();
                chain.cut_now(defs).unwrap();
            }
            10 => {
                self.w.take().unwrap().0.close().unwrap();
                self.resume();
            }
            _ => self.crash(rng),
        }
    }
}

/// The state of the model: each key's tick and value.
type State = BTreeMap<KeyId, (i64, Option<ItemHash>)>;

/// The records in force at `tick` for an answer that starts at piece `from`: the last record of each live key before it,
/// then the largest tick wins, of equal ones the last.
fn in_force(log: &[Rec], from: usize, tick: i64) -> State {
    let mut s = State::new();
    for r in log.iter().filter(|r| r.piece < from) {
        s.insert(r.key, (r.tick, r.value));
    }
    s.retain(|_, v| v.1.is_some());
    for r in log.iter().filter(|r| r.piece >= from && r.tick <= tick) {
        if s.get(&r.key).is_none_or(|v| v.0 <= r.tick) {
            s.insert(r.key, (r.tick, r.value));
        }
    }
    s.retain(|_, v| v.1.is_some());
    s
}

fn given<'a>(places: impl Iterator<Item = &'a KeyPlace>) -> State {
    places.map(|p| (p.key, (p.ticks, Some(p.hash)))).collect()
}

/// The keys with a record in `ticks`, each with the newest one.
fn changed(log: &[Rec], from: i64, to: i64) -> State {
    let mut s = State::new();
    for r in log.iter().filter(|r| (from..=to).contains(&r.tick)) {
        if s.get(&r.key).is_none_or(|v| v.0 <= r.tick) {
            s.insert(r.key, (r.tick, r.value));
        }
    }
    s
}

/// How many answers a run gave and how many of them were whole in either way.
#[derive(Debug, Default)]
struct Tally {
    answers: u64,
    strict: u64,
    rising: u64,
}

struct Judge<'a> {
    setup: Setup,
    log: &'a [Rec],
    /// The number in the whole chain of each piece held
    global: &'a [usize],
    /// Every piece held, none damaged
    intact: bool,
    tally: Tally,
}

impl Judge<'_> {
    /// What `found` says is whole is the model's.
    fn answer(&mut self, c: &ChainPieces<'_, &[u8]>, found: &KeysAtTick, tick: i64, less: bool) {
        self.tally.answers += 1;
        let got = given(found.iter());
        let from = self.global[found.from];
        let why = |what: &str| format!("{what} at tick {tick} (rising() {less}): {found:?}");
        // a key deleted and put again at an earlier tick right after a cut looks as one a stale carry brings back
        let stale = |k: &StaleKey| !k.in_force.deleted || self.setup.rising;
        assert!(!found.mended.iter().any(stale), "{}", why("no stale carry"));
        if self.intact && !less && found.mended.is_empty() {
            assert!(found.is_whole(), "{}", why("intact"));
        }
        if self.intact && self.setup.rising {
            assert!(found.is_whole_if_rising(), "{}", why("intact"));
        }
        if found.is_whole() {
            self.tally.strict += 1;
            let before = self.log.iter().filter(|r| r.piece < from);
            assert!(
                before.into_iter().all(|r| r.tick <= tick),
                "{}",
                why("start")
            );
            assert_eq!(got, in_force(self.log, from, tick), "{}", why("whole"));
        }
        if self.setup.rising && found.is_whole_if_rising() {
            self.tally.rising += 1;
            let want = in_force(self.log, 0, tick);
            assert_eq!(got, want, "{}", why("whole if rising"));
        }
        for p in found.iter() {
            let r = c.read(p).unwrap();
            let named = r.is_named && !r.mark_differs;
            assert!(named || !r.lost.is_empty(), "{p:?}: {r:?}");
            if self.intact {
                let item = r.item.unwrap();
                assert_eq!(ItemHash::of(&item.item), p.hash);
                assert_eq!(item.keyed().unwrap().id(), Some(p.key));
            }
        }
    }

    fn chain(&mut self, c: &ChainPieces<'_, &[u8]>, less: bool) {
        let newest = self.log.iter().map(|r| r.tick).max().unwrap_or(0);
        for tick in (0..=newest + 1).chain([i64::MAX]) {
            let found = c
                .keys_at_tick(track_id(), OwnerId::NONE, b"", tick)
                .unwrap();
            let Some(found) = found else {
                assert!(!self.intact || self.log.is_empty());
                continue;
            };
            self.answer(c, &found, tick, less);
            // a prefix takes its keys out of the same answer
            let some = c.keys_at_tick(track_id(), OwnerId::NONE, b"k1", tick);
            let some = some.unwrap().unwrap();
            let want: Vec<&KeyPlace> = found.iter().filter(|p| p.key.head[1] == b'1').collect();
            assert_eq!(some.iter().collect::<Vec<_>>(), want);
            // from the tick the pieces can answer for, the pieces gone before them don't matter
            let gone = |m: &&Missing| matches!(m.what, MissingWhat::PiecesGone { before: 0, .. });
            if let Some(m) = found.missing.iter().find(gone) {
                let known = found.known_from.is_some_and(|k| k <= tick);
                let carried = |m: &Missing| !matches!(m.what, MissingWhat::NotCarried { .. });
                if self.setup.rising && known && found.missing.iter().all(carried) {
                    assert!(m.settled_if_rising || tick == i64::MAX, "{found:?}");
                }
            }
            for from in [tick, tick - 3, 0].into_iter().filter(|f| *f <= tick) {
                let keys = c
                    .keys_changed(track_id(), OwnerId::NONE, b"", from..=tick)
                    .unwrap()
                    .unwrap();
                let got: State = keys
                    .keys
                    .iter()
                    .map(|p| (p.key, (p.ticks, (!p.deleted).then_some(p.hash))))
                    .collect();
                let trusted = self.setup.rising && keys.is_whole_if_rising();
                if self.intact && self.setup.rising {
                    assert!(trusted, "{keys:?}");
                }
                if keys.is_whole() || trusted {
                    let want = changed(self.log, from, tick);
                    assert_eq!(got, want, "changed in {from}..={tick}: {keys:?}");
                }
            }
        }
    }
}

/// Judge the chain in `all` with the pieces `keep` takes, by their number in the whole chain.
fn judge(
    run: &Run,
    all: &[Vec<u8>],
    starts: &[(usize, u64)],
    keep: impl Fn(usize) -> bool,
    intact: bool,
) -> Tally {
    let there = readers(all);
    let mut pieces = vec![];
    let mut global = vec![];
    for (n, i, start) in listed(&there) {
        let Some(g) = starts.iter().position(|s| *s == (n, start)) else {
            continue;
        };
        if keep(g) {
            pieces.push((there[n].as_ref().unwrap(), i));
            global.push(g);
        }
    }
    let mut judge = Judge {
        setup: run.setup,
        log: &run.log,
        global: &global,
        intact,
        tally: Tally::default(),
    };
    if pieces.is_empty() {
        return judge.tally;
    }
    match ChainPieces::new(&pieces) {
        Ok(c) => {
            judge.chain(&c, false);
            judge.chain(&c.rising(), true);
        }
        // a sector lost at a piece's start may leave no piece that reads
        Err(e) => assert!(!intact, "{e}"),
    }
    let Ok(mut checked) = ChainPieces::new(&pieces) else {
        return judge.tally;
    };
    let stale = checked.check_carries(track_id(), OwnerId::NONE).unwrap();
    let wrong = |k: &StaleKey| !k.in_force.deleted || run.setup.rising;
    assert!(!stale.iter().any(wrong), "{stale:?}");
    judge.chain(&checked, false);
    judge.tally
}

fn setup_of(seed: u64) -> Setup {
    Setup {
        tapes: if seed.is_multiple_of(2) {
            PieceTapes::One
        } else {
            PieceTapes::Each
        },
        short: seed / 4 % 2 == 1,
        rising: seed / 8 % 3 < 2,
    }
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |n| n.parse().expect("a number"))
}

#[expect(
    clippy::print_stderr,
    reason = "a failure shows the seed that gives it"
)]
fn check_part(part: u64) {
    let first = number("KEYS_TICK_SEED", 1);
    let mut damaged = Tally::default();
    for seed in (first..first + number("KEYS_TICK_RUNS", RUNS)).filter(|s| s % PARTS == part) {
        let setup = setup_of(seed);
        // a failure names its seed: the test's output is shown with it
        eprintln!("seed {seed}, {setup:?}");
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut run = Run::new(setup);
        run.put(&mut rng);
        for _ in 0..rng.below(STEPS) {
            run.step(&mut rng);
        }
        if rng.below(2) == 0 {
            run.w.take().unwrap().0.close().unwrap();
        }
        let all = tapes(&run.mem);
        let there = listed(&readers(&all));
        let starts: Vec<(usize, u64)> = there.iter().map(|(n, _, at)| (*n, *at)).collect();
        judge(&run, &all, &starts, |_| true, true);

        let gone = rng.below(1 << starts.len().min(16));
        let lead = rng.below(starts.len() as u64) as usize;
        let mut lost = all.clone();
        for _ in 0..=rng.below(2) {
            let n = rng.below(lost.len() as u64) as usize;
            let at = rng.below(lost[n].len() as u64) as usize / SECTOR * SECTOR;
            let end = (at + SECTOR).min(lost[n].len());
            lost[n][at..end].fill(0);
        }
        for t in [
            judge(&run, &all, &starts, |g| g >= lead, lead == 0),
            judge(&run, &all, &starts, |g| gone >> g & 1 == 0, gone == 0),
            judge(&run, &lost, &starts, |_| true, false),
            judge(&run, &lost, &starts, |g| g >= lead, false),
        ] {
            damaged.answers += t.answers;
            damaged.strict += t.strict;
            damaged.rising += t.rising;
        }
    }
    eprintln!("damaged or with pieces gone: {damaged:?}");
    let some = number("KEYS_TICK_RUNS", RUNS) < RUNS;
    assert!(some || damaged.rising * 4 > damaged.answers, "{damaged:?}");
}

#[test]
fn one_tape() {
    check_part(0);
}

#[test]
fn a_tape_each() {
    check_part(1);
}

#[test]
fn one_tape_again() {
    check_part(2);
}

#[test]
fn a_tape_each_again() {
    check_part(3);
}
