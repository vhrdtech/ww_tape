//! The charts and tables of "Sizes and speeds", "The definitions a new piece carries" and the pages beside them,
//! drawn from the bench reports in `docs/bench/`, one directory per machine (`just bench-book` writes the running
//! machine's). Each chart and table shows every machine over the same rows:
//!
//! - `sample_codecs.svg`: ratio and decode time per data set, fixed point against `ALP` and the best other float codec.
//! - `event_times.svg`: bytes per event and the time to find a tick, per workload and codec.
//! - `chunk_cost.svg`: what the writer spends on a 1 MiB series chunk, by part.
//! - `drive_sizes.svg`: where the bytes of the drive's hour go.
//! - `archive_parallel.svg`: checking a set of piece files one at a time and in parallel, per operation.
//! - `bench_*.txt`: the tables the pages include, a column per machine where the machines differ, each with the bench
//!   and the load average it ran at on each machine.
//! - `bench_machine.txt`: the machines, builds and commits every report of "Sizes and speeds" ran but the chunks
//!   report, and the range of the load average on each.
//! - `bench_chunks_machine.txt`: the same for the chunks report of "Sizes and speeds", rerun on its own.
//! - `bench_handles_machine.txt`: the same for the handles report of "Back-pressure, errors and speed".
//! - `bench_read_check_machine.txt`: the same for the read_check report of "When bytes go bad".
//! - `bench_levels_machine.txt`: the same for the levels report of "Fewer checks, sealed later".
//! - `bench_archive_parallel_machine.txt`: the same for the archive_parallel report of "Checking many pieces at once".
//! - `bench_cases_machine.txt`: the same for the reports of the two case pages, "Keeping what matters of a 10 Gbps
//!   link" and "Keeping the bursts of a fast band".
//!
//! A chart with several series per machine draws a panel per machine on one scale, side by side; one with a single
//! series draws a bar per machine. Values the machines share, such as sizes, show once.
//!
//! The book names a machine by its hardware, as the reports' machine fields give it ([Set]), never by host name.
//! [says] gives the numbers the pages' prose computes from the reports, and the numbers the reports name, each with
//! the machines it holds for.

mod chart;
mod says;

pub use says::{Says, damage, handles, integrity, says};

use anyhow::{Context, ensure};
use chart::{Chart, Panel, Series};
use std::fmt::Write as _;
use std::path::Path;
use ww_tape_bench_report::{Cell, Machine, Report, Table};

/// The bench reports of one machine, read from its directory.
pub struct Reports {
    sample_codecs: Report,
    event_times: Report,
    summaries: Report,
    chunks: Report,
    tracks: Report,
    drive: Report,
    carried: Report,
    memory: Report,
    rf_core: Report,
    rf_chain: Report,
    handles: Report,
    read_check: Report,
    levels: Report,
    ethernet: Report,
    wideband: Report,
    archive_parallel: Report,
}

impl Reports {
    /// The report of bench `name`.
    fn bench(&self, name: &str) -> anyhow::Result<&Report> {
        [
            &self.sample_codecs,
            &self.event_times,
            &self.summaries,
            &self.chunks,
            &self.tracks,
            &self.drive,
            &self.carried,
            &self.memory,
            &self.rf_core,
            &self.rf_chain,
            &self.handles,
            &self.read_check,
            &self.levels,
            &self.ethernet,
            &self.wideband,
            &self.archive_parallel,
        ]
        .into_iter()
        .find(|r| r.bench == name)
        .with_context(|| format!("the report of bench {name}"))
    }
}

/// One machine's reports and the names the book gives it, from the reports' machine fields.
pub struct Set {
    /// The architecture as the prose writes it, `x86-64` or `AArch64`: a sentence that quotes a number only this
    /// machine measured names it.
    pub name: String,
    /// The name with the widest vector extension the kernels may pick: `x86-64 with AVX-512`.
    pub legend: String,
    reports: Reports,
}

/// How the book writes architecture `arch` of a report.
fn arch_name(arch: &str) -> &str {
    match arch {
        "x86_64" => "x86-64",
        "aarch64" => "AArch64",
        a => a,
    }
}

/// How the book writes extension `e` of a report; None for one it doesn't know.
fn extension_name(e: &str) -> Option<&'static str> {
    match e {
        "sse4.2" => Some("SSE4.2"),
        "avx2" => Some("AVX2"),
        "avx512bw+vl" => Some("AVX-512"),
        "neon" => Some("NEON"),
        "crc" => Some("CRC"),
        _ => None,
    }
}

/// The widest vector extension of `m`, as the book writes it: the last one a report lists.
fn widest(m: &Machine) -> Option<&'static str> {
    m.extensions
        .iter()
        .filter_map(|e| extension_name(e))
        .rfind(|e| *e != "CRC")
}

/// The reports of one machine in `dir`, each a release build of a clean commit.
fn read_set(dir: &Path) -> anyhow::Result<Reports> {
    let r = |name: &str| {
        let path = dir.join(format!("{name}.json"));
        let report = Report::read(&path).with_context(|| {
            format!("{}: run `just bench-book` on that machine", path.display())
        })?;
        report.measured()?;
        Ok::<_, anyhow::Error>(report)
    };
    Ok(Reports {
        sample_codecs: r("sample_codecs")?,
        event_times: r("event_times")?,
        summaries: r("summaries")?,
        chunks: r("chunks")?,
        tracks: r("tracks")?,
        drive: r("drive")?,
        carried: r("carried")?,
        memory: r("memory")?,
        rf_core: r("rf_core")?,
        rf_chain: r("rf_chain")?,
        handles: r("handles")?,
        read_check: r("read_check")?,
        levels: r("levels")?,
        ethernet: r("ethernet")?,
        wideband: r("wideband")?,
        archive_parallel: r("archive_parallel")?,
    })
}

/// The sets of every machine: one per directory of `dir`, in the order of the directories' names.
pub fn read(dir: &Path) -> anyhow::Result<Vec<Set>> {
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("{}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    let mut sets: Vec<Set> = Vec::new();
    for d in dirs {
        let reports = read_set(&d)?;
        let m = &reports.drive.machine;
        let name = arch_name(&m.arch).to_owned();
        let legend = widest(m).map_or_else(|| name.clone(), |w| format!("{name} with {w}"));
        ensure!(
            sets.iter().all(|s| s.name != name),
            "two machines of the same architecture, {name}: the book names a machine by it"
        );
        sets.push(Set {
            name,
            legend,
            reports,
        });
    }
    ensure!(
        !sets.is_empty(),
        "no machine's reports in {}",
        dir.display()
    );
    Ok(sets)
}

/// `f` of each machine's reports, in the order of `sets`.
fn each<T>(sets: &[Set], f: impl Fn(&Reports) -> anyhow::Result<T>) -> anyhow::Result<Vec<T>> {
    sets.iter().map(|s| f(&s.reports)).collect()
}

/// The rows every machine has, the same ones in the same order.
fn same_rows<'a>(all: impl IntoIterator<Item = &'a Vec<String>>) -> anyhow::Result<Vec<String>> {
    let mut all = all.into_iter();
    let first = all.next().context("a machine")?;
    for other in all {
        ensure!(
            other == first,
            "the machines' reports have other rows, {other:?} against {first:?}: run `just bench-book` at one commit"
        );
    }
    Ok(first.clone())
}

/// `the same on both machines`, or on every one.
fn same_on(sets: &[Set]) -> &'static str {
    if sets.len() == 2 {
        "the same on both machines"
    } else {
        "the same on every machine"
    }
}

/// `s` with its first letter a capital.
fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The values and tags of one quantity on each machine.
type PerMachine = Vec<(Vec<Vec<Option<f64>>>, Vec<Vec<Option<String>>>)>;

/// The panels of one quantity: one when the machines agree, else one per machine, named by it, on one scale.
fn panels(sets: &[Set], axis: &str, log: bool, digits: usize, per: PerMachine) -> Vec<Panel> {
    let agree = per.windows(2).all(|w| w.first() == w.get(1));
    if agree && sets.len() > 1 {
        let (values, tags) = per.into_iter().next().unwrap_or_default();
        return vec![Panel {
            heading: Some(capital(same_on(sets))),
            axis: axis.to_owned(),
            log,
            digits,
            values,
            tags,
            scale: None,
        }];
    }
    let mut out: Vec<Panel> = sets
        .iter()
        .zip(per)
        .map(|(s, (values, tags))| Panel {
            heading: Some(s.legend.clone()),
            axis: axis.to_owned(),
            log,
            digits,
            values,
            tags,
            scale: None,
        })
        .collect();
    chart::share(&mut out);
    out
}

/// The note of a chart: per machine, the bench and the load average of table `id` of its report `bench`.
fn notes(sets: &[Set], bench: &str, id: &str) -> anyhow::Result<Vec<String>> {
    sets.iter()
        .map(|s| {
            let r = s.reports.bench(bench)?;
            let t = table(r, id)?;
            Ok(format!(
                "just bench-{} on {}, load average {}.",
                bench.replace('_', "-"),
                s.legend,
                t.load()
            ))
        })
        .collect()
}

/// The class of the bars of each machine, where a chart draws a bar per machine.
const MACHINE_CLASSES: [&str; 3] = ["blue", "amber", "green"];

/// A series per machine, named by its legend.
fn machine_series(sets: &[Set]) -> Vec<Series> {
    sets.iter()
        .zip(MACHINE_CLASSES.into_iter().cycle())
        .map(|(s, class)| Series {
            name: s.legend.clone(),
            class,
        })
        .collect()
}

fn table<'r>(report: &'r Report, id: &str) -> anyhow::Result<&'r Table> {
    report
        .get(id)
        .with_context(|| format!("table {id} of bench {}", report.bench))
}

/// The value of `column` in `row`.
fn value(t: &Table, row: &[Cell], column: &str) -> anyhow::Result<f64> {
    let c = t
        .column(column)
        .with_context(|| format!("column {column} of table {}", t.id))?;
    row.get(c)
        .and_then(Cell::value)
        .with_context(|| format!("a number in column {column} of table {}", t.id))
}

/// The text of cell `at` of `row`.
fn text(row: &[Cell], at: usize) -> anyhow::Result<&str> {
    row.get(at)
        .and_then(Cell::as_text)
        .with_context(|| format!("text in cell {at} of a row {row:?}"))
}

/// The rows of `t` whose first cells are `keys`.
fn rows<'t>(t: &'t Table, keys: &[&str]) -> anyhow::Result<Vec<&'t Vec<Cell>>> {
    let mut out = Vec::new();
    for r in &t.rows {
        let mut hit = true;
        for (at, k) in keys.iter().enumerate() {
            hit &= text(r, at)? == *k;
        }
        if hit {
            out.push(r);
        }
    }
    Ok(out)
}

/// The one row of `t` whose first cells are `keys`.
fn row<'t>(t: &'t Table, keys: &[&str]) -> anyhow::Result<&'t Vec<Cell>> {
    let found = rows(t, keys)?;
    ensure!(found.len() == 1, "one row {keys:?} in table {}", t.id);
    found.into_iter().next().context("one row")
}

/// The distinct first cells of `t`'s rows, in order.
fn groups(t: &Table) -> anyhow::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for r in &t.rows {
        let g = text(r, 0)?;
        if !out.iter().any(|o| o == g) {
            out.push(g.to_owned());
        }
    }
    Ok(out)
}

/// `s` without the backticks of Markdown code spans.
fn plain(s: &str) -> String {
    s.replace('`', "")
}

fn series(names: &[(&str, &'static str)]) -> Vec<Series> {
    names
        .iter()
        .map(|&(name, class)| Series {
            name: name.to_owned(),
            class,
        })
        .collect()
}

/// The float codecs besides `ALP`; the bench keeps them to compare, the format has none of them.
const FLOAT_CODECS: [&str; 4] = ["GORILLA", "CHIMP", "FLOAT_DELTA", "FLOAT_DELTA2"];

/// Of the rows of one data set: the fixed-point row, `ALP`'s, and the other float codec of the best ratio.
struct SetRows<'t> {
    fixed: &'t Vec<Cell>,
    alp: &'t Vec<Cell>,
    best: &'t Vec<Cell>,
}

fn set_rows<'t>(t: &'t Table, set: &str) -> anyhow::Result<SetRows<'t>> {
    let all = rows(t, &[set])?;
    let mut fixed = None;
    let mut best: Option<&Vec<Cell>> = None;
    for r in &all {
        let codec = text(r, 1)?;
        if codec.starts_with("DELTA of") {
            fixed = Some(*r);
        } else if FLOAT_CODECS.contains(&codec) {
            let better = match best {
                Some(b) => value(t, r, "Ratio")? > value(t, b, "Ratio")?,
                None => true,
            };
            if better {
                best = Some(*r);
            }
        }
    }
    Ok(SetRows {
        fixed: fixed.with_context(|| format!("the fixed-point row of {set}"))?,
        alp: row(t, &[set, "ALP"])?,
        best: best.with_context(|| format!("the float codecs of {set}"))?,
    })
}

fn sample_codecs(s: &[Set]) -> anyhow::Result<String> {
    let per = each(s, |r| {
        let t = table(&r.sample_codecs, "codecs")?;
        let sets = groups(t)?;
        let (mut ratio, mut decode, mut tags) = (Vec::new(), Vec::new(), Vec::new());
        for set in &sets {
            let s = set_rows(t, set)?;
            let mut rr = Vec::new();
            let mut dd = Vec::new();
            for row in [s.fixed, s.alp, s.best] {
                rr.push(Some(value(t, row, "Ratio")?));
                dd.push(Some(value(t, row, "Decode ns per value")?));
            }
            ratio.push(rr);
            decode.push(dd);
            tags.push(vec![None, None, Some(text(s.best, 1)?.to_owned())]);
        }
        Ok((sets, ratio, decode, tags))
    })?;
    let rows = same_rows(per.iter().map(|p| &p.0))?;
    let lines = vec![
        panels(
            s,
            "Ratio to the raw floats (larger: smaller file)",
            false,
            2,
            per.iter().map(|p| (p.1.clone(), p.3.clone())).collect(),
        ),
        panels(
            s,
            "Decode, ns per value",
            false,
            2,
            per.iter().map(|p| (p.2.clone(), p.3.clone())).collect(),
        ),
    ];
    Ok(Chart {
        label: "Sample codecs per data set: ratio to the raw floats and decode time per value on each machine, fixed point with DELTA against ALP and the best other float codec, named at its bar".to_owned(),
        rows,
        series: series(&[
            ("fixed point, DELTA", "blue"),
            ("ALP", "accent"),
            ("best other float codec", "amber"),
        ]),
        lines,
        note: notes(s, "sample_codecs", "codecs")?,
    }
    .svg())
}

/// The codecs of the event time bench, as its table names them, and their bars' class.
const EVENT_CODECS: [(&str, &str); 4] = [
    ("ww_tape linear groups", "blue"),
    ("delta-of-delta varints", "amber"),
    ("Elias-Fano", "green"),
    ("raw 64-bit ticks", "tint-ink"),
];

fn event_times(s: &[Set]) -> anyhow::Result<String> {
    let per = each(s, |r| {
        let t = table(&r.event_times, "codecs")?;
        let workloads = groups(t)?;
        let mut bytes = Vec::new();
        let mut find = Vec::new();
        for w in &workloads {
            let mut b = Vec::new();
            let mut f = Vec::new();
            for (codec, _) in EVENT_CODECS {
                let row = row(t, &[w, codec])?;
                b.push(Some(value(t, row, "Bytes per event")?));
                f.push(Some(value(t, row, "First at or after a tick ns")?));
            }
            bytes.push(b);
            find.push(f);
        }
        Ok((workloads, bytes, find))
    })?;
    let rows = same_rows(per.iter().map(|p| &p.0))?;
    let lines = vec![
        panels(
            s,
            "Bytes per event (log scale)",
            true,
            3,
            per.iter().map(|p| (p.1.clone(), Vec::new())).collect(),
        ),
        panels(
            s,
            "First at or after a tick, ns",
            false,
            0,
            per.iter().map(|p| (p.2.clone(), Vec::new())).collect(),
        ),
    ];
    Ok(Chart {
        label: "Event start ticks per workload: bytes per event on a log scale, and the time to find the first event at or after a tick on each machine, for ww_tape's linear groups, delta-of-delta varints, Elias-Fano and raw ticks".to_owned(),
        rows,
        series: series(&EVENT_CODECS),
        lines,
        note: notes(s, "event_times", "codecs")?,
    }
    .svg())
}

fn chunk_cost(s: &[Set]) -> anyhow::Result<String> {
    let per = each(s, |r| {
        let t = table(&r.chunks, "writer")?;
        let mut rows = Vec::new();
        let mut us = Vec::new();
        for row in &t.rows {
            rows.push(plain(text(row, 0)?));
            us.push(value(t, row, "ns per chunk")? / 1000.0);
        }
        Ok((rows, us))
    })?;
    let rows = same_rows(per.iter().map(|p| &p.0))?;
    let values = (0..rows.len())
        .map(|i| per.iter().map(|p| p.1.get(i).copied()).collect())
        .collect();
    Ok(Chart {
        label: "What a 1 MiB series chunk costs the writer and its parts, µs per chunk, a bar per machine"
            .to_owned(),
        rows,
        series: machine_series(s),
        lines: vec![vec![Panel {
            heading: None,
            axis: "µs per 1 MiB series chunk".to_owned(),
            log: false,
            digits: 0,
            values,
            tags: Vec::new(),
            scale: None,
        }]],
        note: notes(s, "chunks", "writer")?,
    }
    .svg())
}

fn drive_sizes(s: &[Set]) -> anyhow::Result<String> {
    let per = each(s, |r| {
        let t = table(&r.drive, "sizes")?;
        let mut rows = Vec::new();
        let mut mib = Vec::new();
        for row in &t.rows {
            let part = text(row, 0)?;
            let bytes = value(t, row, "Bytes")?;
            if part == "the recording" || bytes == 0.0 {
                continue;
            }
            rows.push(plain(part));
            mib.push(bytes / f64::from(1 << 20));
        }
        Ok((rows, mib))
    })?;
    let rows = same_rows(per.iter().map(|p| &p.0))?;
    let agree = per.windows(2).all(|w| w.first() == w.get(1));
    let legends: Vec<&str> = s.iter().map(|x| x.legend.as_str()).collect();
    let (series, values, note) = if agree {
        let mib = per.first().map(|p| p.1.clone()).unwrap_or_default();
        (
            vec![Series {
                name: format!("MiB of the hour, {}", same_on(s)),
                class: "blue",
            }],
            mib.into_iter().map(|v| vec![Some(v)]).collect(),
            vec![format!(
                "just bench-drive on {}: sizes change with neither the load nor the machine.",
                legends.join(" and ")
            )],
        )
    } else {
        (
            machine_series(s),
            (0..rows.len())
                .map(|i| per.iter().map(|p| p.1.get(i).copied()).collect())
                .collect(),
            vec![format!(
                "just bench-drive on {}: sizes don't change with the load.",
                legends.join(" and ")
            )],
        )
    };
    Ok(Chart {
        label: "Where the bytes of the drive's hour go, MiB by part of the recording, log scale"
            .to_owned(),
        rows,
        series,
        lines: vec![vec![Panel {
            heading: None,
            axis: "MiB of the drive's hour (log scale)".to_owned(),
            log: true,
            digits: 3,
            values,
            tags: Vec::new(),
            scale: None,
        }]],
        note,
    }
    .svg())
}

/// The archive bench's three operations, as the report names their tables, and how a row of the chart names each.
const ARCHIVE_OPS: [(&str, &str); 3] = [
    ("verify", "verify, Full"),
    ("range_hash", "range hash, CrcOnly"),
    ("resume", "resume, unclosed"),
];

fn archive_parallel(s: &[Set]) -> anyhow::Result<String> {
    let per = each(s, |r| {
        let mut rate = Vec::new();
        let mut tags = Vec::new();
        for (id, _) in ARCHIVE_OPS {
            let t = table(&r.archive_parallel, id)?;
            ensure!(
                t.rows.len() == 2,
                "table {id}: one row one at a time, one in parallel"
            );
            let mut rr = Vec::new();
            let mut tt = Vec::new();
            for row in &t.rows {
                rr.push(Some(value(t, row, "GB/s at the median")?));
                let speedup = value(t, row, "Speedup at the median")?;
                tt.push((speedup != 1.0).then(|| format!("{speedup:.2}×")));
            }
            rate.push(rr);
            tags.push(tt);
        }
        Ok((rate, tags))
    })?;
    Ok(Chart {
        label: "Checking a set of piece files one at a time and in parallel on each machine: GB/s at the median run, with the speedup at the parallel bar".to_owned(),
        rows: ARCHIVE_OPS.iter().map(|(_, name)| (*name).to_owned()).collect(),
        series: series(&[("one piece at a time", "tint-ink"), ("in parallel (rayon)", "blue")]),
        lines: vec![panels(s, "GB/s at the median run", false, 2, per)],
        note: notes(s, "archive_parallel", "verify")?,
    }
    .svg())
}

/// A number as a page shows it: whole numbers of five digits or more in groups of three, split by spaces.
pub(crate) fn shown(c: &Cell) -> String {
    match c {
        Cell::Num { value, digits: 0 } if value.abs() >= 10_000.0 => {
            grouped(&format!("{value:.0}"))
        }
        c => c.to_string(),
    }
}

/// A whole number's digits in groups of three, split by spaces.
pub(crate) fn grouped(s: &str) -> String {
    let (sign, digits) = s.split_at(usize::from(s.starts_with('-')));
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    format!("{sign}{out}")
}

/// The count of leading columns that name a row: those holding text in every row of every table, at least one.
fn key_columns(ts: &[&Table]) -> usize {
    let width = ts.first().map_or(0, |t| t.columns.len());
    let text = |c: usize| {
        ts.iter().all(|t| {
            t.rows
                .iter()
                .all(|r| r.get(c).is_some_and(|x| x.as_text().is_some()))
        })
    };
    (0..width).take_while(|&c| text(c)).count().max(1)
}

/// The most columns a table shows with a column per machine; a wider one shows the machines' values in one cell.
const TABLE_COLUMNS_MAX: usize = 8;

/// A column of a page's table: its name, its cells as shown, and whether it holds numbers.
type PageColumn = (String, Vec<String>, bool);

/// Whether any of `cells` is a number.
fn numeric(cells: &[&Cell]) -> bool {
    cells.iter().any(|c| c.value().is_some())
}

/// The columns of a table with a column per machine where the machines differ, named by the machine.
fn split_columns(sets: &[Set], columns: &[(String, Vec<Vec<&Cell>>)]) -> Vec<PageColumn> {
    let mut out = Vec::new();
    for (name, all) in columns {
        if let [one] = all.as_slice() {
            out.push((
                name.clone(),
                one.iter().map(|c| shown(c)).collect(),
                numeric(one),
            ));
            continue;
        }
        for (s, cells) in sets.iter().zip(all) {
            out.push((
                format!("{name}, {}", s.name),
                cells.iter().map(|c| shown(c)).collect(),
                numeric(cells),
            ));
        }
    }
    out
}

/// The columns of a table with each machine's value in one cell where the machines differ, `a / b` in the order of
/// the machines its name gives; a row where they agree shows its value once.
fn paired_cells(sets: &[Set], columns: &[(String, Vec<Vec<&Cell>>)]) -> Vec<PageColumn> {
    let order: Vec<&str> = sets.iter().map(|s| s.name.as_str()).collect();
    let mut out = Vec::new();
    for (name, all) in columns {
        if let [one] = all.as_slice() {
            out.push((
                name.clone(),
                one.iter().map(|c| shown(c)).collect(),
                numeric(one),
            ));
            continue;
        }
        let rows = all.first().map_or(0, Vec::len);
        let cells = (0..rows)
            .map(|i| {
                let mut row: Vec<String> = all
                    .iter()
                    .map(|cells| cells.get(i).map_or_else(String::new, |c| shown(c)))
                    .collect();
                if row.windows(2).all(|w| w.first() == w.get(1)) {
                    row.truncate(1);
                }
                row.join(" / ")
            })
            .collect();
        out.push((
            format!("{name}, {}", order.join(" / ")),
            cells,
            all.iter().any(|c| numeric(c)),
        ));
    }
    out
}

/// Table `id` of bench `bench` as Markdown a page includes, every machine in it, then the line saying which bench it
/// is and its load on each machine.
///
/// The rows are the same on every machine. A column whose cells are the same on every machine shows once. Any other
/// shows once per machine, named by it, up to [TABLE_COLUMNS_MAX] columns; a wider table shows the machines' values
/// of such a column in one cell.
fn markdown(sets: &[Set], bench: &str, id: &str) -> anyhow::Result<String> {
    let reports = sets
        .iter()
        .map(|s| s.reports.bench(bench))
        .collect::<anyhow::Result<Vec<&Report>>>()?;
    let ts = reports
        .iter()
        .map(|r| table(r, id))
        .collect::<anyhow::Result<Vec<&Table>>>()?;
    let first = *ts.first().context("a machine")?;
    ensure!(
        !first.rows.is_empty(),
        "table {id} of bench {bench}: no rows"
    );
    for t in &ts {
        ensure!(
            t.columns == first.columns && t.rows.len() == first.rows.len(),
            "table {id} of bench {bench} has other columns or rows on another machine: run `just bench-book` at one commit"
        );
    }
    let key = key_columns(&ts);
    for (i, r) in first.rows.iter().enumerate() {
        for t in &ts {
            ensure!(
                t.rows.get(i).and_then(|o| o.get(..key)) == r.get(..key),
                "row {i} of table {id} of bench {bench} differs between machines"
            );
        }
    }
    // each column of the table: its name, and each machine's cells, one list where the machines agree
    let mut columns: Vec<(String, Vec<Vec<&Cell>>)> = Vec::new();
    for (c, name) in first.columns.iter().enumerate() {
        let mut all = ts
            .iter()
            .map(|t| {
                t.rows
                    .iter()
                    .map(|r| r.get(c).context("a cell per column"))
                    .collect::<anyhow::Result<Vec<&Cell>>>()
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        if c < key || all.windows(2).all(|w| w.first() == w.get(1)) {
            all.truncate(1);
        }
        columns.push((name.clone(), all));
    }
    let split = columns.iter().map(|(_, all)| all.len()).sum::<usize>();
    let page = if split <= TABLE_COLUMNS_MAX {
        split_columns(sets, &columns)
    } else {
        paired_cells(sets, &columns)
    };
    let names: Vec<&str> = page.iter().map(|(n, _, _)| n.as_str()).collect();
    let mut out = format!("| {} |\n", names.join(" | "));
    let align: Vec<&str> = page
        .iter()
        .map(|(_, _, number)| if *number { "---:" } else { "---" })
        .collect();
    writeln!(out, "|{}|", align.join("|"))?;
    for i in 0..first.rows.len() {
        let cells: Vec<&str> = page
            .iter()
            .map(|(_, cells, _)| cells.get(i).map_or("", String::as_str))
            .collect();
        writeln!(out, "| {} |", cells.join(" | "))?;
    }
    let loads: Vec<String> = sets
        .iter()
        .zip(&ts)
        .map(|(s, t)| format!("{} on {}", t.load(), s.legend))
        .collect();
    write!(
        out,
        "\n`just bench-{}`, load average {}.\n",
        bench.replace('_', "-"),
        loads.join("; ")
    )?;
    Ok(out)
}

/// The reports of "Sizes and speeds" but the chunks report.
fn sizes_reports(r: &Reports) -> Vec<&Report> {
    vec![
        &r.drive,
        &r.sample_codecs,
        &r.event_times,
        &r.summaries,
        &r.tracks,
        &r.carried,
        &r.memory,
        &r.rf_core,
        &r.rf_chain,
    ]
}

/// The machine, build and commit of `all`, one report's those of every other.
fn one_run<'r>(all: &[&'r Report]) -> anyhow::Result<&'r Report> {
    let first = *all.first().context("a report")?;
    for x in all {
        ensure!(
            x.machine == first.machine && x.build == first.build && x.commit == first.commit,
            "bench {} ran on another machine, build or commit than bench {}: run `just bench-book` again",
            x.bench,
            first.bench
        );
    }
    Ok(first)
}

/// How a page names build `b` of `commit`: `a release build at opt-level 3 of commit `abc1234``.
fn build_of(r: &Report) -> String {
    format!(
        "a {} build at opt-level {} of commit `{}`",
        r.build.profile, r.build.opt_level, r.commit
    )
}

/// The paragraph saying where the reports `pick` gives of each machine ran: the machines, builds and commits, and the
/// range of the load on each.
fn machine_of(sets: &[Set], pick: impl Fn(&Reports) -> Vec<&Report>) -> anyhow::Result<String> {
    let mut runs = Vec::new();
    for s in sets {
        let all = pick(&s.reports);
        runs.push((s, one_run(&all)?, all));
    }
    let builds: Vec<String> = runs.iter().map(|(_, r, _)| build_of(r)).collect();
    let shared = builds.windows(2).all(|w| w.first() == w.get(1));
    let count = runs.first().map_or(0, |(_, _, all)| all.len());
    let ran = if count == 1 {
        "The bench ran"
    } else {
        "The benches ran"
    };
    let machines = match sets.len() {
        1 => "one machine".to_owned(),
        2 => "two machines".to_owned(),
        n => format!("{n} machines"),
    };
    let mut out = if shared {
        format!(
            "{ran} on {machines}, each {}:\n\n",
            builds.first().map_or("", String::as_str)
        )
    } else {
        format!("{ran} on {machines}:\n\n")
    };
    for ((s, first, all), build) in runs.iter().zip(&builds) {
        let loads = all
            .iter()
            .flat_map(|x| &x.tables)
            .flat_map(|t| [t.load_before, t.load_after])
            .flatten()
            .map(|l| l.one);
        let lo = loads.clone().fold(f64::MAX, f64::min);
        let hi = loads.fold(0.0f64, f64::max);
        let m = &first.machine;
        let kind = if m.virtual_machine {
            "a virtual machine"
        } else {
            "a machine"
        };
        let mut about: Vec<String> = Vec::new();
        if m.cpu != "unknown CPU" {
            about.push(m.cpu.clone());
        }
        let ext: Vec<&str> = m
            .extensions
            .iter()
            .filter_map(|e| extension_name(e))
            .collect();
        if !ext.is_empty() {
            about.push(ext.join(", "));
        }
        let about = if about.is_empty() {
            String::new()
        } else {
            format!(" ({})", about.join("; "))
        };
        let memory = m
            .memory_bytes
            .map_or_else(String::new, |b| format!(" and {} GiB of memory", b >> 30));
        let jobs = first
            .build
            .jobs
            .map_or_else(|| "the default jobs".to_owned(), |j| format!("{j} jobs"));
        let build = if shared {
            String::new()
        } else {
            format!(", {build}")
        };
        writeln!(
            out,
            "- {}: {kind} with {} logical CPUs{about}{memory}{build}, built with {jobs}. The load average ran from \
             {lo:.2} to {hi:.2} across the tables.",
            s.legend, m.cpus,
        )?;
    }
    Ok(out)
}

/// Every chart and table, drawn from the reports of every machine in `dir`.
pub fn figures(dir: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let s = read(dir)?;
    let mut out = vec![
        ("sample_codecs.svg".to_owned(), sample_codecs(&s)?),
        ("event_times.svg".to_owned(), event_times(&s)?),
        ("chunk_cost.svg".to_owned(), chunk_cost(&s)?),
        ("drive_sizes.svg".to_owned(), drive_sizes(&s)?),
        ("archive_parallel.svg".to_owned(), archive_parallel(&s)?),
        (
            "bench_machine.txt".to_owned(),
            machine_of(&s, sizes_reports)?,
        ),
        (
            "bench_chunks_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.chunks])?,
        ),
        (
            "bench_handles_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.handles])?,
        ),
        (
            "bench_read_check_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.read_check])?,
        ),
        (
            "bench_levels_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.levels])?,
        ),
        (
            "bench_archive_parallel_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.archive_parallel])?,
        ),
        (
            "bench_cases_machine.txt".to_owned(),
            machine_of(&s, |r| vec![&r.ethernet, &r.wideband])?,
        ),
    ];
    for (bench, id) in [
        ("drive", "sizes"),
        ("drive", "items"),
        ("drive", "write"),
        ("sample_codecs", "codecs"),
        ("event_times", "codecs"),
        ("event_times", "ends"),
        ("summaries", "summaries"),
        ("summaries", "kernels"),
        ("chunks", "writer"),
        ("chunks", "timeline-0"),
        ("chunks", "timeline-4096"),
        ("chunks", "long-timeline"),
        ("tracks", "add"),
        ("tracks", "puts"),
        ("tracks", "idle"),
        ("carried", "pieces"),
        ("carried", "caps"),
        ("carried", "room"),
        ("carried", "state"),
        ("memory", "heap"),
        ("rf_core", "writer"),
        ("rf_core", "reader"),
        ("rf_chain", "chain"),
        ("rf_chain", "read"),
        ("handles", "events"),
        ("handles", "iq"),
        ("read_check", "read"),
        ("levels", "write"),
        ("levels", "seal"),
        ("ethernet", "writer"),
        ("ethernet", "payload"),
        ("ethernet", "window"),
        ("ethernet", "triage"),
        ("wideband", "writer"),
        ("wideband", "overview"),
        ("wideband", "window"),
        ("wideband", "triage"),
        ("archive_parallel", "verify"),
        ("archive_parallel", "range_hash"),
        ("archive_parallel", "resume"),
        ("archive_parallel", "blake3_raw"),
    ] {
        out.push((format!("bench_{bench}_{id}.txt"), markdown(&s, bench, id)?));
    }
    Ok(out)
}
