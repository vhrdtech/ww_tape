//! The fault found through pages.
//!
//! A reader takes the pages of a track's lists whose rows reach a time, counts a list's chunks from its rows, reads one
//! summary level alone, lists a series track's stretches and asks the state at a tick. The chapters on reading include
//! the marked sections of this file; [Fault::find](crate::fault::Fault::find) runs them after the steps of the whole
//! list and counts the bytes each reads.

use ww_tape::index::{IndexEntry, KeptFacts, ListKey};
use ww_tape::reader::ByteSource;
use ww_tape::{BlockKind, Slot, TapeReader};

use crate::fault::{Counted, FaultError, Read, fault_at};
use crate::key;
use exact_units::origins::DeviceMicros;

/// The lists a track's pages are of: their key, pages and entries, from the page rows alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lists {
    /// Pages of the track in the piece.
    pub pages: usize,
    /// Each list as the pages say it: its key, its pages and its entries.
    pub lists: Vec<(ListKey, usize, usize)>,
    /// What listing the pages read.
    pub read: Read,
}

/// The window of ticks a query takes: the pages that reach it, and the chunks they hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// Pages of the series list.
    pub of: usize,
    /// Pages whose rows reach the window, read.
    pub taken: usize,
    /// Entries those pages hold.
    pub read_entries: usize,
    /// The chunks of the window, in file order.
    pub chunks: Vec<IndexEntry>,
    /// What taking the pages and reading them cost, the listing included.
    pub read: Read,
}

/// A list's chunks, items and bytes from its page rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub kept: KeptFacts,
    /// What listing the series list's pages cost: its rows, and no entry.
    pub read: Read,
}

/// One summary level of the drive's recording, read from its own list in every piece.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub level: u8,
    /// Entries of the level in all pieces.
    pub entries: usize,
    /// What reading those lists cost.
    pub read: Read,
}

/// The stretches of `phase_a` in the fault's piece and the timeline taken from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stretches {
    /// Rows of the stretch list: runs of samples on one grid at one scale.
    pub rows: usize,
    /// The first sample of the first row and the end of the last.
    pub samples: (u64, u64),
    /// What listing the stretches cost.
    pub read: Read,
    /// Stretches of the timeline of the series.
    pub timeline: usize,
    /// What the timeline cost, the track's entries included.
    pub timeline_read: Read,
}

/// The state of the `mode` track at the fault, by tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateByTick {
    /// Pages of the puts to the track, and of the definitions.
    pub pages: usize,
    pub definition_pages: usize,
    /// The item in force at the fault and its time on the board's clock.
    pub item: Vec<u8>,
    pub at: DeviceMicros<i64>,
    /// Nothing newer can hide.
    pub whole: bool,
    /// What the lookup cost, the pages listed included.
    pub read: Read,
    /// Puts in the last five minutes before the fault, and what listing them cost.
    pub recent: usize,
    pub recent_read: Read,
}

/// Everything the paged path of the book's reading chapter measures on the drive's recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paged {
    pub lists: Lists,
    pub window: Window,
    pub facts: Facts,
    pub level: Level,
    pub stretches: Stretches,
    pub state: StateByTick,
}

/// The pages of `phase_a` in piece `piece`, by list.
pub fn lists<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    src: &Counted<'_>,
) -> Result<Lists, FaultError<S::Error>> {
    // --8<-- [start:track_pages]
    let pages = reader.track_pages(piece, key("phase_a").id())?; // heads and page rows, no entry
    let mut lists: Vec<(ListKey, usize, usize)> = Vec::new();
    for page in &pages {
        match lists.last_mut() {
            Some((key, n, entries)) if *key == page.key => {
                *n += 1;
                *entries += page.count;
            }
            _ => lists.push((page.key, 1, page.count)),
        }
    }
    // --8<-- [end:track_pages]
    Ok(Lists {
        pages: pages.len(),
        lists,
        read: src.take(),
    })
}

/// The chunks of `phase_a` within a second of the fault, from the pages whose rows reach that second.
pub fn window<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    src: &Counted<'_>,
) -> Result<Window, FaultError<S::Error>> {
    let fault = fault_at().raw();
    let (from, to) = (fault - 1_000_000, fault + 1_000_000);
    let (mut taken, mut read_entries) = (0, 0);
    // --8<-- [start:window]
    let pages = reader.list_pages(piece, key("phase_a").id(), ListKey::SERIES)?;
    let mut chunks = Vec::new();
    for page in pages.iter().filter(|p| p.row.reaches_ticks(from, to)) {
        let entries = reader.page_entries(piece, page)?; // one page, checked against its row
        chunks.extend(
            entries
                .into_iter()
                .filter(|e| e.first_tick < to && e.last_tick >= from),
        );
    }
    // --8<-- [end:window]
    for page in pages.iter().filter(|p| p.row.reaches_ticks(from, to)) {
        taken += 1;
        read_entries += page.count;
    }
    Ok(Window {
        of: pages.len(),
        taken,
        read_entries,
        chunks,
        read: src.take(),
    })
}

/// The chunks, items and bytes of `phase_a`'s series list in the piece, from its rows alone.
pub fn facts<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    src: &Counted<'_>,
) -> Result<Facts, FaultError<S::Error>> {
    // --8<-- [start:facts]
    let pages = reader.list_pages(piece, key("phase_a").id(), ListKey::SERIES)?;
    let rows: Vec<_> = pages.iter().map(|p| p.row).collect();
    let kept = KeptFacts::of_rows(&rows).ok_or(FaultError::Missing("group facts in the rows"))?;
    // kept.kept chunks, kept.items samples, kept.bytes block bytes, kept.gaps and kept.copies
    // --8<-- [end:facts]
    Ok(Facts {
        kept,
        read: src.take(),
    })
}

/// One summary level of `phase_a` in every piece, read from its own list.
pub fn level<S: ByteSource>(
    reader: &TapeReader<S>,
    level: u8,
    src: &Counted<'_>,
) -> Result<Level, FaultError<S::Error>> {
    let mut entries = 0;
    for piece in 0..reader.pieces().len() {
        // --8<-- [start:level]
        let pages = reader.track_pages(piece, key("phase_a").id())?; // the page rows name each list's key
        let mut found = Vec::new();
        for page in pages
            .iter()
            .filter(|p| p.key.kind == BlockKind::Summary && p.key.level == level)
        {
            found.extend(reader.page_entries(piece, page)?); // only this level's pages
        }
        // --8<-- [end:level]
        entries += found.len();
    }
    Ok(Level {
        level,
        entries,
        read: src.take(),
    })
}

/// The stretches of `phase_a` in the piece, and its timeline.
pub fn stretches<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    period: ww_tape::Ratio64,
    src: &Counted<'_>,
) -> Result<Stretches, FaultError<S::Error>> {
    // --8<-- [start:stretches]
    let rows = reader
        .series_stretches(piece, key("phase_a").id())?
        .ok_or(FaultError::Missing("stretches stated by the final index"))?;
    // each row: a run of samples on one grid at one scale, without a chunk head read
    // --8<-- [end:stretches]
    let read = src.take();
    let samples = (
        rows.first().map_or(0, |r| r.first_item.get()),
        rows.last().map_or(0, |r| r.end_item.get()),
    );
    let (timeline, errors) = reader.series_timeline(piece, key("phase_a").id(), period)?;
    if let Some(lost) = errors.into_iter().next() {
        return Err(lost.into()); // a chunk of the timeline that did not read
    }
    Ok(Stretches {
        rows: rows.len(),
        samples,
        read,
        timeline: timeline.stretches().len(),
        timeline_read: src.take(),
    })
}

/// The mode in force at the fault by tick, and the puts of the minutes before it.
pub fn state<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    mode: ww_tape::TrackNum,
    src: &Counted<'_>,
) -> Result<StateByTick, FaultError<S::Error>> {
    let fault = fault_at().raw();
    let (pages, definition_pages) = (
        reader.state_pages(piece, mode)?.len(),
        reader.definition_pages(piece)?.len(),
    );
    _ = src.take();
    // --8<-- [start:state_at_tick]
    let lookup = reader.state_at_tick(piece, Slot::State { track: mode }, fault)?;
    let record = lookup.item.as_ref().ok_or(FaultError::Missing("mode"))?;
    // record.item is the mode in force at the tick, wherever its block lies
    // --8<-- [end:state_at_tick]
    let read = src.take();
    // --8<-- [start:state_entries_in]
    let five_minutes = 5 * 60_000_000;
    let puts = reader.state_entries_in(piece, mode, fault - five_minutes..=fault)?;
    // --8<-- [end:state_entries_in]
    let recent_read = src.take();
    Ok(StateByTick {
        pages,
        definition_pages,
        item: record.item.clone(),
        at: DeviceMicros::from_raw(record.at.map_or(0, |t| t.ticks)),
        whole: lookup.is_whole(),
        read,
        recent: puts.len(),
        recent_read,
    })
}

/// Run every step of the paged path.
pub fn run<S: ByteSource>(
    reader: &TapeReader<S>,
    piece: usize,
    level_of_overview: u8,
    period: ww_tape::Ratio64,
    mode: ww_tape::TrackNum,
    src: &Counted<'_>,
) -> Result<Paged, FaultError<S::Error>> {
    Ok(Paged {
        lists: lists(reader, piece, src)?,
        window: window(reader, piece, src)?,
        facts: facts(reader, piece, src)?,
        level: level(reader, level_of_overview, src)?,
        stretches: stretches(reader, piece, period, src)?,
        state: state(reader, piece, mode, src)?,
    })
}

/// What the paged steps find and read, as the reading chapter shows it.
impl core::fmt::Display for Paged {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let read = |r: &Read| format!("{} bytes in {}", r.bytes, r.reads_said());
        let (l, w, k) = (&self.lists, &self.window, &self.facts.kept);
        writeln!(out, "Finding the fault in the last piece through pages:")?;
        writeln!(out)?;
        writeln!(out, "| Step | Finds | Reads |")?;
        writeln!(out, "|---|---|---:|")?;
        let lists: Vec<String> = l
            .lists
            .iter()
            .map(|(key, pages, entries)| {
                let what = match key.kind {
                    BlockKind::Series => "chunks".to_owned(),
                    BlockKind::Summary => format!("summary level {}", key.level),
                    other => format!("{other:?}"),
                };
                format!("{what}: {entries} entries in {pages} pages")
            })
            .collect();
        writeln!(
            out,
            "| track_pages | {} pages of phase_a; {} | {} |",
            l.pages,
            lists.join("; "),
            read(&l.read)
        )?;
        let chunks: Vec<String> = w
            .chunks
            .iter()
            .map(|e| {
                format!(
                    "{} to {}",
                    crate::fault::clock(e.first_tick),
                    crate::fault::clock(e.last_tick)
                )
            })
            .collect();
        writeln!(
            out,
            "| window | {} of {} pages of the chunks reach the second either side, {} entries read: {} | {} |",
            w.taken,
            w.of,
            w.read_entries,
            chunks.join(", "),
            read(&w.read)
        )?;
        writeln!(
            out,
            "| group facts | {} chunks kept, {} samples, {} bytes of blocks, {} gaps, {} copies | {} |",
            k.kept,
            k.items.get(),
            k.bytes.get(),
            k.gaps,
            k.copies,
            read(&self.facts.read)
        )?;
        let v = &self.level;
        writeln!(
            out,
            "| level {} | {} entries in the four pieces | {} |",
            v.level,
            v.entries,
            read(&v.read)
        )?;
        let s = &self.stretches;
        writeln!(
            out,
            "| series_stretches | {} stretch of samples {}..{} | {} |",
            s.rows,
            s.samples.0,
            s.samples.1,
            read(&s.read)
        )?;
        writeln!(
            out,
            "| series_timeline | {} stretch of the timeline | {} |",
            s.timeline,
            read(&s.timeline_read)
        )?;
        let t = &self.state;
        writeln!(
            out,
            "| state_pages, definition_pages | {} pages of puts to mode; {} of definitions | |",
            t.pages, t.definition_pages
        )?;
        writeln!(
            out,
            "| state_at_tick | {:?} from {}, whole {} | {} |",
            String::from_utf8_lossy(&t.item),
            crate::fault::clock(t.at.raw()),
            t.whole,
            read(&t.read)
        )?;
        writeln!(
            out,
            "| state_entries_in | {} puts to mode in the five minutes before the fault | {} |",
            t.recent,
            read(&t.recent_read)
        )?;
        Ok(())
    }
}
