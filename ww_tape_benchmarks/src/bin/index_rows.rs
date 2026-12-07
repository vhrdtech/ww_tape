//! What reading and writing a final index's fixed layouts costs per entry and per row: its entries read unchecked
//! and checked by list, its page rows, its directory's lists read in turn and found by binary search, its stretch
//! rows, and the whole block written. Prints a Markdown table of ns per entry or row, the best of `--rounds` rounds,
//! with the load average around it.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_precision_loss,
    clippy::indexing_slicing,
    clippy::print_stdout,
    reason = "a bench reads no file of others: it computes sizes and rates freely, fails by panicking and prints its table"
)]

use clap::Parser;
use std::hint::black_box;
use ww_tape::chunk::ChunkHead;
use ww_tape::index::{IndexKind, ListKey, TrackList, TrackStretches, index_len, write_index};
use ww_tape::{
    Block, BlockId, BlockKind, EndMode, IndexBlock, IndexEntry, IndexHead, ItemNum, Magnitude,
    SeriesGrid, SessionTag, StretchRow, TrackId, TrackNum,
};
use ww_tape_bench::{Bench, Cell, Common, Measure, ns_per, ns_per_try};

#[derive(Parser)]
#[command(
    name = "index_rows",
    about = "ww_tape final index: ns per entry and per row of its entries, page rows, lists and stretch rows",
    version = vc_build::version!(),
    after_long_help = "Examples:
  just bench-index-rows
  just bench-index-rows --tracks 4 --chunks 1024 --rounds 3
  index_rows --json docs/bench/index_rows.json"
)]
struct Args {
    #[command(flatten)]
    common: Common,
    /// Series tracks in the index.
    #[arg(long, default_value_t = 16)]
    tracks: u32,
    /// Chunks of each track: its entries.
    #[arg(long, default_value_t = 448)]
    chunks: u32,
    /// Chunks of a track between gaps in its samples: each run of them is one stretch row.
    #[arg(long, default_value_t = 16)]
    run: u32,
    /// Rounds; the best is kept.
    #[arg(long, default_value_t = 20)]
    rounds: u32,
}

/// A track's stretch rows.
type Stretches = (TrackId, Vec<StretchRow>);

/// Samples per chunk.
const CHUNK_ITEMS: u32 = 1024;
/// Bytes of each chunk block the entries name.
const CHUNK_LEN: usize = 4096;
/// Ticks per sample.
const PERIOD_TICKS: i64 = 1000;

/// The entries of `args.tracks` series tracks of `args.chunks` chunks each, sorted as a final index takes them, and
/// each track's stretch rows: a run of `args.run` chunks, then a gap of one chunk's samples.
fn entries(args: &Args) -> anyhow::Result<(Vec<IndexEntry>, Vec<Stretches>)> {
    let grid = SeriesGrid::start(0, 0, Magnitude::ONE);
    let mut entries = Vec::new();
    let mut stretches = Vec::new();
    for t in 0..args.tracks {
        let track_id = TrackId::new(0x1000 + u64::from(t));
        let mut rows = Vec::new();
        for k in 0..args.chunks {
            let first = (u64::from(k) + u64::from(k / args.run)) * u64::from(CHUNK_ITEMS);
            let first_tick = first.cast_signed() * PERIOD_TICKS;
            let last_tick = first_tick + (i64::from(CHUNK_ITEMS) - 1) * PERIOD_TICKS;
            let head = ChunkHead {
                kind: BlockKind::Series,
                track_id,
                track_number: TrackNum::try_new(t + 1).ok_or_else(|| anyhow::anyhow!("track 0"))?,
                first_item: ItemNum::new(first),
                count: CHUNK_ITEMS,
                first_tick,
                last_tick,
                latest_end: last_tick,
                time_mode: 0,
                end_mode: EndMode::Absent,
                grid: Some(grid),
                tile: ww_tape::TileCoords::NONE,
                level: 0,
            };
            // the chunks of all tracks interleave in the file
            let offset = (u64::from(k) * u64::from(args.tracks) + u64::from(t)) * CHUNK_LEN as u64;
            let e = IndexEntry::of_chunk(offset, CHUNK_LEN, &head)
                .ok_or_else(|| anyhow::anyhow!("a chunk too long"))?;
            anyhow::ensure!(
                StretchRow::merge(&mut rows, StretchRow::of_entry(&e, grid)),
                "stretches out of order"
            );
            entries.push(e);
        }
        stretches.push((track_id, rows));
    }
    Ok((entries, stretches))
}

/// ns per entry and per row of each part of a final index of `args.tracks` × `args.chunks` series chunks.
fn rows(bench: &Bench, args: &Args) -> anyhow::Result<Measure> {
    let ie = |e: ww_tape::IndexError| anyhow::anyhow!("{e:?}");
    let (entries, stretches) = entries(args)?;
    let stretches: Vec<TrackStretches<'_>> = stretches
        .iter()
        .map(|(track_id, rows)| TrackStretches {
            track_id: *track_id,
            rows,
        })
        .collect();
    let head = IndexHead {
        kind: IndexKind::Final,
        self_offset: entries.len() as u64 * CHUNK_LEN as u64,
        prev: None,
        page_entries: 64,
    };
    let id = BlockId::new(SessionTag::writable(1), 1);
    let mut buf = vec![0u8; index_len(&head, &entries, &stretches)];
    write_index(&mut buf, id, &head, &entries, &stretches, &[]).map_err(ie)?;
    let block = Block::read(&buf).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let ix = IndexBlock::read(&block).map_err(ie)?;
    let lists: Vec<TrackList> = ix.lists().collect();
    let pages: usize = lists.iter().map(|l| ix.page_count(l)).sum();
    let stretch_rows = ix.stretch_rows();
    let mut table = bench.table(
        "index_rows",
        &format!(
            "A final index of {} entries in {} lists, {pages} page rows and {stretch_rows} stretch rows: ns per entry or row.",
            entries.len(),
            lists.len(),
        ),
        &["Part", "Per", "Count", "ns each"],
    );
    let n = entries.len();
    let mut add = |part: &str, per: &str, count: usize, ns: f64| {
        table.row(vec![
            Cell::text(part),
            Cell::text(per),
            Cell::num(count as f64, 0),
            Cell::num(ns, 1),
        ]);
    };

    let ns = ns_per(args.rounds, 1, |_| {
        ix.entries()
            .map(|e| e.first_item.get())
            .fold(0, u64::wrapping_add)
    });
    add("entries, unchecked", "entry", n, ns / n as f64);

    let ns = ns_per_try(args.rounds, 1, |_| {
        for l in &lists {
            let (at, len) = ix.list_range(l);
            let es = ix.list_entries(l, &buf[at..at + len]).map_err(ie)?;
            black_box(es.map(|e| e.count).sum::<u64>());
        }
        Ok(())
    })?;
    add("entries, checked by list", "entry", n, ns / n as f64);

    let ns = ns_per(args.rounds, 1, |_| {
        lists
            .iter()
            .flat_map(|l| ix.pages(l))
            .map(|r| r.first_item.get())
            .fold(0, u64::wrapping_add)
    });
    add("page rows", "row", pages, ns / pages as f64);

    let ns = ns_per(args.rounds, 1, |_| {
        ix.lists().map(|l| u64::from(l.count)).sum()
    });
    add(
        "directory lists",
        "list",
        lists.len(),
        ns / lists.len() as f64,
    );

    let ns = ns_per(args.rounds, lists.len(), |i| {
        let l = &lists[i];
        ix.list(l.track_id, ListKey::SERIES)
            .map_or(0, |l| u64::from(l.first))
    });
    add("directory lookup", "list", lists.len(), ns);

    let ns = ns_per_try(args.rounds, 1, |_| {
        for l in &lists {
            let rows = ix.stretches(l).map_err(ie)?;
            black_box(rows.map(|r| r.map(|r| r.end_item.get()).sum::<u64>()));
        }
        Ok(())
    })?;
    add(
        "stretch rows, checked",
        "row",
        stretch_rows,
        ns / stretch_rows as f64,
    );

    let ns = ns_per_try(args.rounds, 1, |_| {
        black_box(write_index(&mut buf, id, &head, &entries, &stretches, &[]).map_err(ie)?);
        Ok(())
    })?;
    add("write_index", "entry", n, ns / n as f64);
    Ok(table)
}

fn main() -> anyhow::Result<()> {
    let args: Args = ww_tape_bench::args();
    let mut bench = Bench::start(
        "index_rows",
        vc_build::build_info!(),
        &args.common,
        vec![
            ("tracks", args.tracks.to_string()),
            ("chunks", args.chunks.to_string()),
            ("run", args.run.to_string()),
            ("rounds", args.rounds.to_string()),
        ],
    )?;
    println!("{}", bench.header());
    let table = rows(&bench, &args)?;
    println!("{}", bench.push(table));
    bench.finish()
}
