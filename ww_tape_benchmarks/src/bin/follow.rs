//! What a follower of files costs (`ww_tape_fs::follow::ChainFollower`): handing out every block of a large tape that is
//! there already, from its first block, and a look that finds nothing new. Both for a tape still open in one file and
//! for a closed chain of piece files. Prints Markdown tables, the best of `--rounds` rounds, with the load average
//! around them. The files are in the page cache: the follower is measured, not the drive.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::print_stdout,
    reason = "a bench reads no file of others: it computes sizes and rates freely, fails by panicking and prints its table"
)]

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Parser;
use exact_units::Count;
use ww_tape::{
    ChainOptions, Codec, ColumnKind, ColumnSpec, CutPolicy, OwnerId, PieceTapes, SyncPolicy,
    WriterOptions,
};
use ww_tape_bench::{Bench, Cell, Common, ns_per_try};
use ww_tape_benchmarks::series::{definitions, head};
use ww_tape_fs::follow::{ChainFollower, FollowOptions};

#[derive(Parser)]
#[command(
    name = "follow",
    about = "ww_tape follower: MB/s over a tape that is there, ns per look that finds nothing new",
    version = vc_build::version!(),
    after_long_help = "Examples:
  just bench-follow
  just bench-follow --mib 64 --rounds 3
  follow --chunk-kib 4 --json target/follow.json"
)]
struct Args {
    #[command(flatten)]
    common: Common,
    /// Bytes of samples of each tape, MiB.
    #[arg(long, default_value_t = 256)]
    mib: usize,
    /// Bytes of samples per series chunk, KiB.
    #[arg(long, default_value_t = 64)]
    chunk_kib: usize,
    /// Series chunks per piece of the chain of piece files.
    #[arg(long, default_value_t = 256)]
    cut_chunks: u64,
    /// Looks per round that find nothing new.
    #[arg(long, default_value_t = 100_000)]
    looks: usize,
    /// Rounds; the best is kept.
    #[arg(long, default_value_t = 5)]
    rounds: u32,
    /// The directory the tapes are written in, in one of their own that is removed at the end; the system's directory
    /// for temporary files by default.
    #[arg(long)]
    dir: Option<PathBuf>,
}

/// Write a tape of `args` at `path` as `tapes` says, closed or left open.
fn write(args: &Args, path: &Path, tapes: PieceTapes, close: bool) -> anyhow::Result<()> {
    let len = args.chunk_kib * 1024;
    let samples: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len,
    };
    let cut = match tapes {
        PieceTapes::Each => CutPolicy {
            chunks: Count::new(args.cut_chunks),
            ..CutPolicy::default()
        },
        PieceTapes::One => CutPolicy::default(),
    };
    let options = ChainOptions {
        cut,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            ..WriterOptions::default()
        },
        tapes,
    };
    if tapes == PieceTapes::Each {
        std::fs::create_dir_all(path)?;
    }
    let (defs, track) = definitions()?;
    let mut chain = ww_tape_fs::chain::create(path, OwnerId::NONE, 0, &[], options)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    for k in 0..(args.mib * 1024 / args.chunk_kib) as u64 {
        let head = head(track, k, u32::try_from(len / 2)?)?;
        chain
            .write_chunk(&defs, &head, &[(spec, samples.as_slice())])
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    }
    if close {
        chain.close().map_err(|e| anyhow::anyhow!("{e:?}"))?;
    }
    Ok(())
}

/// Hand out every block there is: how many, and their bytes.
fn drain(f: &mut ChainFollower) -> anyhow::Result<(u64, u64)> {
    let (mut blocks, mut bytes) = (0, 0);
    while let Some(b) = f.try_next()? {
        blocks += 1;
        bytes += black_box(b.block.bytes()).len() as u64;
    }
    Ok((blocks, bytes))
}

fn run(bench: &mut Bench, args: &Args, dir: &Path) -> anyhow::Result<()> {
    let mut table = bench.table(
        "follow",
        &format!(
            "A follower over {} MiB of series chunks of {} KiB, in the page cache: every block from the first, then a look that finds nothing new; best of {} rounds.",
            args.mib, args.chunk_kib, args.rounds
        ),
        &["Tape", "Blocks", "MB", "ms", "GB/s", "ns per look"],
    );
    for (name, tapes, close) in [
        ("one file, open", PieceTapes::One, false),
        ("piece files, closed", PieceTapes::Each, true),
    ] {
        let path = dir.join(if close { "pieces" } else { "open.wwt" });
        write(args, &path, tapes, close)?;
        let options = FollowOptions {
            tapes,
            ..FollowOptions::default()
        };
        let mut best = Duration::MAX;
        let mut read = (0, 0);
        for _ in 0..args.rounds {
            let start = Instant::now();
            let mut f = ChainFollower::new(&path, options)?;
            read = drain(&mut f)?;
            best = best.min(start.elapsed());
        }
        anyhow::ensure!(
            read.1 > (args.mib as u64) << 20,
            "the follower read the whole tape"
        );
        let mut f = ChainFollower::new(&path, options)?;
        drain(&mut f)?;
        let look = ns_per_try(args.rounds, args.looks, |_| {
            anyhow::ensure!(black_box(f.try_next()?).is_none(), "nothing new");
            Ok(())
        })?;
        let seconds = best.as_secs_f64();
        table.row(vec![
            Cell::text(name),
            Cell::num(read.0 as f64, 0),
            Cell::num(read.1 as f64 / 1e6, 0),
            Cell::num(seconds * 1e3, 1),
            Cell::num(read.1 as f64 / 1e9 / seconds, 2),
            Cell::num(look, 0),
        ]);
    }
    println!("{}", bench.push(table));
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let args: Args = ww_tape_bench::args();
    let mut bench = Bench::start(
        "follow",
        vc_build::build_info!(),
        &args.common,
        vec![
            ("MiB", args.mib.to_string()),
            ("chunk KiB", args.chunk_kib.to_string()),
            ("cut chunks", args.cut_chunks.to_string()),
            ("looks", args.looks.to_string()),
            ("rounds", args.rounds.to_string()),
        ],
    )?;
    println!("{}", bench.header());
    let parent = args.dir.clone().unwrap_or_else(std::env::temp_dir);
    let dir = parent.join(format!("ww_tape_bench_follow_{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let ran = run(&mut bench, &args, &dir);
    std::fs::remove_dir_all(&dir)?;
    ran?;
    bench.finish()
}
