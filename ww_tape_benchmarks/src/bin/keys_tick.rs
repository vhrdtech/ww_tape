//! Every key of a keyed track as of a tick over a chain ([ChainPieces::keys_at_tick], TRACK-19): 100 000 keys of 4
//! bytes put in groups of 100, then changed one by one, a tick each group or change, in one piece and in 20 cut evenly.
//! Asked at a tick near the start, in the middle and near the end, with no trust in the clock and with
//! [ChainPieces::rising]. Cold is a new reader of each piece, its opening left out; warm is the same readers asked
//! again. Then what [ChainPieces::keys_changed] costs for the last 100 ticks, and reading every value. Prints
//! Markdown tables, the best of `--rounds` rounds, with the load average.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::indexing_slicing,
    clippy::print_stdout,
    reason = "a bench reads no file of others: it computes sizes and rates freely, fails by panicking and prints its table"
)]

use std::hint::black_box;
use std::time::{Duration, Instant};

use clap::Parser;
use shrink_wrap::prelude::*;
use ww_tape::reader::ChainPieces;
use ww_tape::{
    ChainOptions, ClockSpec, Definitions, EventsDef, GroupPut, Items, MemPieces, OwnerId,
    PieceChain, PieceTapes, Segment, StatePolicy, SyncPolicy, TapeReader, TrackId, TrackKind,
    TrackRepeat, TrackSpec, clock_key, track_key,
};
use ww_tape_bench::{Bench, Cell, Common};

#[derive(Parser)]
#[command(
    name = "keys_tick",
    about = "ww_tape: every key of a keyed track as of a tick, over the pieces of a chain",
    version = vc_build::version!(),
    after_long_help = "Examples:
  just bench-keys-tick
  keys_tick --keys 10000 --rounds 3"
)]
struct Args {
    #[command(flatten)]
    common: Common,
    /// Rounds, the best one counts.
    #[arg(long, default_value_t = 5)]
    rounds: u32,
    /// Keys, each put once and changed once.
    #[arg(long, default_value_t = 100_000)]
    keys: u32,
    /// Bytes of a value.
    #[arg(long, default_value_t = 64)]
    value: usize,
}

/// Keys put in one group.
const GROUP: u32 = 100;
const OWNER: OwnerId = OwnerId([0x4b; 32]);

fn spec(clock: ww_tape::ClockNum) -> TrackSpec<'static> {
    TrackSpec {
        key: track_key(0x4b, &[Segment::Name("parts")]),
        clock,
        dimensions: RefVec::Slice { slice: &[] },
        items: Items::RawBytes,
        label: "parts",
        repeat: TrackRepeat::Keyed(StatePolicy::DEFAULT),
        kind: TrackKind::Events(EventsDef::INSTANTS),
        relations: RefVec::Slice { slice: &[] },
        owner: [0; 32],
        defined_twice: false,
    }
}

fn track_id() -> TrackId {
    spec(ww_tape::ClockNum::new(1)).key.id()
}

/// The chain in `pieces` pieces, a tape each, and its last tick.
fn chain(args: &Args, pieces: i64) -> anyhow::Result<(Vec<Vec<u8>>, i64)> {
    let d = |e: ww_tape::DescribeError| anyhow::anyhow!("{e:?}");
    let e = |e: ww_tape::WriteError<_>| anyhow::anyhow!("{e:?}");
    let mem = MemPieces::new();
    let mut options = ChainOptions {
        tapes: PieceTapes::Each,
        ..ChainOptions::default()
    };
    options.writer.sync = SyncPolicy::None;
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options).map_err(e)?;
    let mut defs = Definitions::new();
    let clock = ClockSpec::order(clock_key(0x4b, &[], 0), "edits");
    let clock = defs.define_clock(clock).map_err(d)?;
    let track = defs.define_track(spec(clock)).map_err(d)?;
    let ticks = i64::from(args.keys.div_ceil(GROUP) + args.keys);
    let mut value = vec![0x5a; args.value.max(8)];
    let mut tick = 0;
    let mut cut = 1;
    let mut step = |chain: &mut PieceChain<MemPieces>, keys: std::ops::Range<u32>| {
        if tick >= ticks * cut / pieces {
            chain.cut_now(&defs).map_err(e)?;
            cut += 1;
        }
        value[..8].copy_from_slice(&tick.to_le_bytes());
        let keys: Vec<[u8; 4]> = keys.map(u32::to_be_bytes).collect();
        let group: Vec<GroupPut<'_>> = keys
            .iter()
            .map(|k| GroupPut::key(track, tick, k, &value))
            .collect();
        chain.put_group(&defs, &group).map_err(e)?;
        tick += 1;
        anyhow::Ok(())
    };
    for k in (0..args.keys).step_by(GROUP as usize) {
        step(&mut chain, k..(k + GROUP).min(args.keys))?;
    }
    for k in 0..args.keys {
        // the changes jump over the keys
        let k = u32::try_from(u64::from(k) * 7919 % u64::from(args.keys))?;
        step(&mut chain, k..k + 1)?;
    }
    chain.close().map_err(e)?;
    let tapes: anyhow::Result<Vec<Vec<u8>>> = (0..)
        .map_while(|k| mem.get(&k).transpose())
        .map(|t| Ok(t?.to_vec()?))
        .collect();
    let tapes = tapes?;
    anyhow::ensure!(tapes.len() as i64 == pieces, "{} pieces", tapes.len());
    Ok((tapes, ticks - 1))
}

type Readers<'a> = Vec<TapeReader<&'a [u8]>>;

fn open(tapes: &[Vec<u8>]) -> anyhow::Result<Readers<'_>> {
    tapes
        .iter()
        .map(|t| TapeReader::open(&t[..]).map_err(|e| anyhow::anyhow!("{e:?}")))
        .collect()
}

fn pieces<'r, 't>(
    there: &'r Readers<'t>,
    rising: bool,
) -> anyhow::Result<ChainPieces<'r, &'t [u8]>> {
    let list: Vec<_> = there.iter().map(|r| (r, 0)).collect();
    let c = ChainPieces::new(&list).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok(if rising { c.rising() } else { c })
}

fn ms(d: Duration) -> Cell {
    Cell::num(d.as_secs_f64() * 1e3, 1)
}

/// The shortest time `f` gives over the rounds.
fn best(rounds: u32, mut f: impl FnMut() -> anyhow::Result<Duration>) -> anyhow::Result<Duration> {
    let mut out = Duration::MAX;
    for _ in 0..rounds.max(1) {
        out = out.min(f()?);
    }
    Ok(out)
}

fn main() -> anyhow::Result<()> {
    let args: Args = ww_tape_bench::args();
    let mut bench = Bench::start(
        "keys_tick",
        vc_build::build_info!(),
        &args.common,
        vec![
            ("keys", args.keys.to_string()),
            ("value bytes", args.value.to_string()),
            ("rounds", args.rounds.to_string()),
        ],
    )?;
    println!("{}", bench.header());
    let id = track_id();
    let r = |e: ww_tape::ReadError<_>| anyhow::anyhow!("{e:?}");
    let chains = [1, 20].map(|n| (n, chain(&args, n)));
    let mut table = bench.table(
        "keys",
        &format!(
            "Every key as of a tick, from the index alone: {} keys put in groups of {GROUP}, then each changed once.",
            args.keys
        ),
        &[
            "Pieces",
            "Tick at",
            "Clock rises",
            "Keys",
            "Starts at piece",
            "Cold (ms)",
            "Warm (ms)",
        ],
    );
    for (n, built) in &chains {
        let (tapes, last) = built.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
        for (name, tick) in [
            ("1 %", last / 100),
            ("50 %", last / 2),
            ("99 %", last * 99 / 100),
        ] {
            for rising in [false, true] {
                let ask = |there: &Readers<'_>| -> anyhow::Result<_> {
                    let start = Instant::now();
                    let c = pieces(there, rising)?;
                    let found = c.keys_at_tick(id, OwnerId::NONE, b"", tick).map_err(r)?;
                    let took = start.elapsed();
                    let found = found.ok_or_else(|| anyhow::anyhow!("the track"))?;
                    anyhow::ensure!(found.is_whole_if_rising());
                    Ok((took, black_box(found)))
                };
                let cold = best(args.rounds, || Ok(ask(&open(tapes)?)?.0))?;
                let there = open(tapes)?;
                let found = ask(&there)?.1;
                let warm = best(args.rounds, || Ok(ask(&there)?.0))?;
                table.row(vec![
                    Cell::count(n.unsigned_abs()),
                    Cell::text(name),
                    Cell::text(if rising { "trusted" } else { "not trusted" }),
                    Cell::count(found.iter().count() as u64),
                    Cell::count(found.from as u64),
                    ms(cold),
                    ms(warm),
                ]);
            }
        }
    }
    println!("{}", bench.push(table));
    let mut table = bench.table(
        "beside",
        "What goes with it, cold and at the newest tick, the clock trusted.",
        &["Pieces", "What", "Keys", "Took (ms)"],
    );
    for (n, built) in &chains {
        let (tapes, last) = built.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut keys = 0;
        let took = best(args.rounds, || {
            let there = open(tapes)?;
            let start = Instant::now();
            let c = pieces(&there, true)?;
            let ticks = last - 99..=*last;
            let found = c.keys_changed(id, OwnerId::NONE, b"", ticks).map_err(r)?;
            let took = start.elapsed();
            keys = found.map_or(0, |f| f.keys.len());
            Ok(took)
        })?;
        table.row(vec![
            Cell::count(n.unsigned_abs()),
            Cell::text("keys changed in the last 100 ticks"),
            Cell::count(keys as u64),
            ms(took),
        ]);
        let took = best(args.rounds.min(2), || {
            let there = open(tapes)?;
            let mut c = pieces(&there, true)?;
            let start = Instant::now();
            let stale = c.check_carries(id, OwnerId::NONE).map_err(r)?;
            anyhow::ensure!(stale.is_empty());
            Ok(start.elapsed())
        })?;
        table.row(vec![
            Cell::count(n.unsigned_abs()),
            Cell::text("the carry of every piece checked"),
            Cell::count(0),
            ms(took),
        ]);
        let there = open(tapes)?;
        let c = pieces(&there, true)?;
        let found = c.keys_at_tick(id, OwnerId::NONE, b"", *last).map_err(r)?;
        let found = found.ok_or_else(|| anyhow::anyhow!("the track"))?;
        let some: Vec<_> = found.iter().step_by(100).collect();
        let took = best(args.rounds, || {
            let start = Instant::now();
            for p in &some {
                anyhow::ensure!(black_box(c.read(p).map_err(r)?).is_named);
            }
            Ok(start.elapsed())
        })?;
        table.row(vec![
            Cell::count(n.unsigned_abs()),
            Cell::text("one value in 100 read"),
            Cell::count(some.len() as u64),
            ms(took),
        ]);
    }
    println!("{}", bench.push(table));
    bench.finish()
}
