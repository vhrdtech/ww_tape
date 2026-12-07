//! The program of the book's Part IV finds the fault at minute 52 in the drive's full hour and prints what the
//! chapters quote (`docs/generated/fault.txt`): the pieces, the blocks a query reads, the mode, the frames, the current, the
//! overview from summaries, the checks, and the bytes each step reads.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use std::path::Path;

use example_capture::about;
use example_drive::fault::{BEFORE_US, Fault, Read, fault_us};
use example_drive::{Drive, EMERGENCY_ID, LIMIT_MA, Mode, grouped};

#[test]
fn book_output_part_iv_finds_the_fault_and_prints_what_the_chapters_quote() {
    let recording = Drive::full().record().expect("the hour records");
    let f = Fault::find(&recording.pieces).expect("the fault is found");
    ww_tape_book_outputs::check("fault.txt", &f.to_string());
    ww_tape_book_outputs::check("paged.txt", &f.paged.to_string());

    rounded_on_the_pages(&f);
    assert_eq!(f.opened.piece, 3, "the fault is in the last of four pieces");
    let (before, at) = (&f.modes[0], &f.modes[1]);
    assert_eq!(
        f.modes.len(),
        2,
        "a mode for the second before the fault and the second after it"
    );
    assert_eq!(
        (before.item.as_slice(), at.item.as_slice()),
        (Mode::Run.item(), Mode::Fault.item())
    );
    assert!(before.whole && at.whole, "nothing newer can hide");
    assert!(
        f.emergency_first(),
        "the first frame after the fault is the emergency frame"
    );
    assert_eq!(f.frames.frames[0].id, EMERGENCY_ID);
    assert!(f.frames.frames[0].us >= fault_us());
    assert_eq!(
        f.current.samples.len(),
        usize::try_from(BEFORE_US / 40).expect("in usize")
    );
    assert!(
        i32::from(f.current.peak.1.unsigned_abs()) > LIMIT_MA,
        "the current passes the limit before the fault"
    );
    let zoom = f.overview.zoom..f.overview.zoom + 1024;
    assert!(
        zoom.contains(&f.current.peak.0),
        "the zoom lands on the node of the peak"
    );
    assert!(f.checked.whole && f.checked.verified.iter().all(|&v| v));
    assert_eq!(
        f.check_read.bytes - f.len,
        f.verify_cost.extra(),
        "verify reads the chain once, a header per block, the final indexes twice, and not the closes and tails"
    );
    assert!(f.same.same && f.same.stated == f.same.chunks);
}

/// A page of the book with its line breaks and indents as single spaces, so that a phrase matches across lines.
fn page(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs")
        .join(name);
    let text = std::fs::read_to_string(&path).expect("a book page");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The pages quote the sizes the program prints, rounded where their precision doesn't matter (docs/writers.md,
/// "Numbers"): each phrase holds `about` of the exact value.
fn rounded_on_the_pages(f: &Fault) {
    let (index, reading) = (page("index.md"), page("reading.md"));
    let (events, series) = (page("events.md"), page("series.md"));
    let (summaries, copies) = (page("summaries.md"), page("copies.md"));
    let (o, v) = (&f.overview, &f.verify_cost);
    for (name, text, phrase) in [
        (
            "index.md",
            &index,
            format!("the example's {} recording", about(f.len)),
        ),
        (
            "index.md",
            &index,
            format!("reads about {}", about(f.open_read.bytes)),
        ),
        (
            "index.md",
            &index,
            format!("then reads about {}", about(f.find_read.bytes)),
        ),
        (
            "reading.md",
            &reading,
            format!("about {} in all", about(f.len)),
        ),
        (
            "reading.md",
            &reading,
            format!(
                "opening reads about {} in {} reads",
                about(f.open_read.bytes),
                f.open_read.reads
            ),
        ),
        (
            "reading.md",
            &reading,
            format!(
                "It reads about {} in {} reads",
                about(f.find_read.bytes),
                f.find_read.reads
            ),
        ),
        (
            "reading.md",
            &reading,
            format!("lies about {} behind", about(f.modes[0].behind)),
        ),
        (
            "reading.md",
            &reading,
            format!("lies about {} behind", about(f.modes[1].behind)),
        ),
        (
            "reading.md",
            &reading,
            format!(
                "read about {} in {} reads",
                about(f.mode_read.bytes),
                f.mode_read.reads
            ),
        ),
        (
            "events.md",
            &events,
            format!("a block of about {}", about(u64::from(f.frames.block_len))),
        ),
        (
            "events.md",
            &events,
            format!(
                "The step reads about {} in {} reads",
                about(f.frames_read.bytes),
                f.frames_read.reads
            ),
        ),
        (
            "series.md",
            &series,
            format!("a block of about {}", about(u64::from(f.current.block_len))),
        ),
        (
            "series.md",
            &series,
            format!(
                "The step reads about {} in {} reads",
                about(f.current_read.bytes),
                f.current_read.reads
            ),
        ),
        (
            "summaries.md",
            &summaries,
            format!("chunks]] hold about {}", about(o.sample_bytes)),
        ),
        (
            "summaries.md",
            &summaries,
            format!(
                "about {} in {} reads, and no sample",
                about(o.read.bytes),
                o.read.reads
            ),
        ),
        (
            "summaries.md",
            &summaries,
            format!(
                "take about {} in {} reads",
                about(o.index_read.bytes),
                o.index_read.reads
            ),
        ),
        (
            "summaries.md",
            &summaries,
            format!(
                "The zoom reads about {} in {} reads",
                about(o.zoom_read.bytes),
                o.zoom_read.reads
            ),
        ),
        (
            "copies.md",
            &copies,
            format!(
                "it reads about {} in {} reads",
                about(f.check_read.bytes),
                grouped(f.check_read.reads)
            ),
        ),
        (
            "copies.md",
            &copies,
            format!(
                "about {} more than the recording's {}",
                about(v.extra()),
                about(f.len)
            ),
        ),
        (
            "copies.md",
            &copies,
            format!("{} headers of 32 bytes", grouped(v.blocks)),
        ),
        (
            "copies.md",
            &copies,
            format!("final index]] whole | about {} |", about(v.index)),
        ),
        (
            "copies.md",
            &copies,
            format!("as it replays the blocks | about {} |", about(v.entries)),
        ),
        (
            "copies.md",
            &copies,
            format!("closes and tails | none of their {} |", about(v.unread)),
        ),
        (
            "copies.md",
            &copies,
            format!(
                "reads about {} in {} reads",
                about(f.same_read.bytes),
                f.same_read.reads
            ),
        ),
    ]
    .into_iter()
    .chain(paged_phrases(f, &page("index_pages.md"), &reading))
    {
        assert!(text.contains(&phrase), "docs/{name} says {phrase:?}");
    }
}

/// What the reading chapter says of the paged path, as the program prints it.
fn paged_phrases<'a>(
    f: &Fault,
    pages: &'a String,
    reading: &'a String,
) -> Vec<(&'static str, &'a String, String)> {
    use ww_tape::BlockKind;
    let p = &f.paged;
    let kept = &p.facts.kept;
    let read = |r: &Read| format!("{} in {} reads", about(r.bytes), r.reads);
    let lists = &p.lists.lists;
    assert_eq!(lists.len(), 6, "the page says six lists");
    assert_eq!(
        (kept.copies, kept.gaps),
        (0, 1),
        "the page says no copy and one gap"
    );
    let chunks = lists.iter().find(|(k, ..)| k.kind == BlockKind::Series);
    let chunks = chunks.expect("the chunks are a list");
    let levels: Vec<String> = lists
        .iter()
        .filter(|(k, ..)| k.kind == BlockKind::Summary)
        .map(|(_, _, entries)| entries.to_string())
        .collect();
    let (last, rest) = levels.split_last().expect("summary levels");
    assert_eq!(p.window.taken, 1, "the page says only one page reaches");
    let phrases = [
        format!("Its {} chunks are one", chunks.2),
        format!("with {} and {last} entries", rest.join(", ")),
        format!("Listing the pages reads about {}", read(&p.lists.read)),
        format!(
            "Its {} blocks in the four pieces take about {}",
            p.level.entries,
            read(&p.level.read)
        ),
        format!(
            "The whole lists of the same four pieces take about {}",
            read(&f.overview.index_read)
        ),
        format!(
            "Of the {} pages of `phase_a`'s chunks, only one reaches",
            p.window.of
        ),
        format!("This takes about {}", read(&p.window.read)),
        format!(
            "state {} chunks of {} samples in about {} of blocks, with no copy and one gap",
            kept.kept,
            grouped(kept.items.get()),
            about(kept.bytes.get())
        ),
        format!("Reading the rows takes about {}", read(&p.facts.read)),
        format!(
            "one stretch, from sample {} to {}",
            grouped(p.stretches.samples.0),
            grouped(p.stretches.samples.1)
        ),
        format!("It takes about {}", read(&p.stretches.read)),
        format!(
            "Its {} reads, about {}, are",
            p.stretches.timeline_read.reads,
            about(p.stretches.timeline_read.bytes)
        ),
    ];
    let state = [
        format!("reading about {}", read(&p.state.read)),
        format!("by reading about {}", read(&p.state.recent_read)),
    ];
    let on_pages = phrases.into_iter().map(|p| ("index_pages.md", pages, p));
    let in_reading = state.into_iter().map(|p| ("reading.md", reading, p));
    on_pages.chain(in_reading).collect()
}
