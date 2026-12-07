//! The stretches of a series track in a final index (FMT-19, [TapeReader::series_stretches]): a row per run of samples
//! on one grid and scale, kept by the writer over resumes, cuts and appends, read by the timeline in place of chunk
//! heads and checked by verify; a track whose grids the writer doesn't know states none.

use std::collections::BTreeMap;

use ww_tape::index::StretchRow;
use ww_tape::{
    ChainOptions, CutPolicy, IndexBlock, ItemNum, Magnitude, MemPieces, MemSink, OwnerId,
    PieceChain, SeriesGrid, TapeReader, TapeWriter, TrackId,
};

use crate::grid_starts::{
    Planned, column, defs, entries, from_every_head, one_piece, period, plan,
};

/// The stretches of track `id` in piece 0 of `bytes`, and its timeline checked against every head; the piece holds.
fn stretches_of(bytes: &[u8], id: TrackId) -> Option<Vec<StretchRow>> {
    let r = TapeReader::open(bytes).unwrap();
    assert!(r.verify(0).unwrap().holds);
    let (t, errors) = r.series_timeline(0, id, period()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(t, from_every_head(&r, id));
    r.series_stretches(0, id).unwrap()
}

/// The row of samples `first..end` of `planned`, on the grid of the chunk at `first`.
fn row(planned: &[(Planned, bool)], first: u64, end: u64) -> StretchRow {
    let at = |s: u64| planned.iter().find(|(p, _)| p.first == s).unwrap().0;
    let last = planned
        .iter()
        .find(|(p, _)| p.first + u64::from(p.count) == end)
        .unwrap()
        .0;
    let ticks = |p: Planned| {
        p.grid
            .chunk_ticks(period(), ItemNum::new(p.first), p.count)
            .unwrap()
    };
    StretchRow {
        first_item: ItemNum::new(first),
        end_item: ItemNum::new(end),
        first_tick: ticks(at(first)).0,
        last_tick: ticks(last).1,
        grid: at(first).grid,
    }
}

/// Four stretches of 40 samples in chunks of 8, the scale changing at each and a new grid at the third: a row each.
/// A chunk lost in the second splits its row in two on the same grid.
#[test]
fn a_closed_piece_states_a_stretch_per_grid_and_scale() {
    let (_, _, id) = defs();
    let planned = plan(4, 40, 8, &[2]);
    let got = stretches_of(&one_piece(&planned, &[]), id).unwrap();
    let want: Vec<_> = (0..4).map(|s| row(&planned, s * 40, s * 40 + 40)).collect();
    assert_eq!(got, want);
    assert_ne!(got[1].grid.grid_tick, got[2].grid.grid_tick, "a new grid");

    let lost = planned.iter().position(|(p, _)| p.first == 56).unwrap();
    let got = stretches_of(&one_piece(&planned, &[lost]), id).unwrap();
    let want = [
        row(&planned, 0, 40),
        row(&planned, 40, 56),
        row(&planned, 64, 80),
        row(&planned, 80, 120),
        row(&planned, 120, 160),
    ];
    assert_eq!(got, want);
}

/// Write `chunks` in `order` into one closed piece; its bytes.
fn written_in(chunks: &[Planned], order: &[usize]) -> Vec<u8> {
    let (defs, track, id) = defs();
    let mut w = crate::resume::begin(0);
    let mut cache = BTreeMap::new();
    for k in order {
        let p = chunks[*k];
        let col = column(&mut cache, p.count);
        w.write_chunk(&defs, &p.head(track, id), &[col]).unwrap();
    }
    let tape = w.sink().tape();
    w.close().unwrap();
    tape.to_vec().unwrap()
}

/// Chunks out of sample order join their stretch as in order; a chunk on another grid starts its own.
#[test]
fn chunks_out_of_sample_order_join_their_stretch() {
    let (_, _, id) = defs();
    let g1 = SeriesGrid::start(0, 1_000, Magnitude::ONE);
    let milli = g1.rescaled(Magnitude::pow10(-3));
    let at = |first, grid| Planned {
        first,
        count: 8,
        grid,
    };
    let planned = |chunks: &[Planned]| -> Vec<(Planned, bool)> {
        chunks.iter().map(|p| (*p, false)).collect()
    };
    let one = [at(0, g1), at(8, g1), at(16, g1)];
    let got = stretches_of(&written_in(&one, &[0, 2, 1]), id).unwrap();
    assert_eq!(got, [row(&planned(&one), 0, 24)]);
    let two = [at(0, g1), at(8, milli), at(16, milli)];
    let got = stretches_of(&written_in(&two, &[2, 0, 1]), id).unwrap();
    assert_eq!(got, [row(&planned(&two), 0, 8), row(&planned(&two), 8, 24)]);
}

/// Two chunks giving the same samples two grids: the track states none, and the timeline reads its heads.
#[test]
fn two_grids_over_the_same_samples_state_none() {
    let (_, _, id) = defs();
    let g1 = SeriesGrid::start(0, 1_000, Magnitude::ONE);
    let milli = g1.rescaled(Magnitude::pow10(-3));
    let chunks = [
        Planned {
            first: 0,
            count: 8,
            grid: g1,
        },
        Planned {
            first: 4,
            count: 8,
            grid: milli,
        },
    ];
    let bytes = written_in(&chunks, &[0, 1]);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(r.series_stretches(0, id).unwrap(), None);
}

/// A scale longer than a row holds: the track states none, and the timeline from its heads is the one from every
/// head.
#[test]
fn a_scale_a_row_does_not_hold_states_none() {
    let (_, _, id) = defs();
    let long = Magnitude::ratio(u64::MAX / 3, u64::MAX / 7 - 2);
    let grid = SeriesGrid::start(0, 1_000, long);
    let p = |first| Planned {
        first,
        count: 8,
        grid,
    };
    let chunks = [p(0), p(8)];
    let too_long = StretchRow {
        first_item: ItemNum::new(0),
        end_item: ItemNum::new(16),
        first_tick: 0,
        last_tick: 0,
        grid,
    };
    assert_eq!(
        too_long.encode(),
        None,
        "the scale takes more than 15 bytes"
    );
    assert_eq!(stretches_of(&written_in(&chunks, &[0, 1]), id), None);
}

/// A crash after any chunk, resumed in the piece, closes with the stretches of the piece written whole; so does an
/// append to the closed piece.
#[test]
fn a_resume_and_an_append_state_the_stretches_whole() {
    let (defs, track, id) = defs();
    let planned = plan(3, 24, 8, &[1]);
    let whole = stretches_of(&one_piece(&planned, &[]), id).unwrap();
    assert_eq!(whole.len(), 3);
    let mut cache = BTreeMap::new();
    for after in 1..planned.len() {
        let case = format!("after {after}");
        let mut w = crate::resume::begin(0);
        let tape = w.sink().tape();
        for (p, _) in &planned[..after] {
            let col = column(&mut cache, p.count);
            w.write_chunk(&defs, &p.head(track, id), &[col]).unwrap();
        }
        // a crash
        drop(w);
        let (mut w, _) = crate::reclose::reopen(&tape.to_vec().unwrap(), 0);
        let tape = w.sink().tape();
        for (p, _) in &planned[after..] {
            let col = column(&mut cache, p.count);
            w.write_chunk(&defs, &p.head(track, id), &[col]).unwrap();
        }
        w.close().unwrap();
        assert_eq!(
            stretches_of(&tape.to_vec().unwrap(), id).unwrap(),
            whole,
            "{case}"
        );

        // a close, then an append
        let mut w = crate::resume::begin(0);
        for (p, _) in &planned[..after] {
            let col = column(&mut cache, p.count);
            w.write_chunk(&defs, &p.head(track, id), &[col]).unwrap();
        }
        let first = crate::reclose::close(w);
        let (mut w, _) = crate::reclose::reopen(&first, 0);
        for (p, _) in &planned[after..] {
            let col = column(&mut cache, p.count);
            w.write_chunk(&defs, &p.head(track, id), &[col]).unwrap();
        }
        let both = crate::reclose::close(w);
        assert_eq!(stretches_of(&both, id).unwrap(), whole, "{case}");
    }
}

/// A chain cut every 2 chunks: each piece states the stretches of its own chunks, and together they are the whole
/// recording's.
#[test]
fn a_cut_states_each_piece_its_own_stretches() {
    let (defs, track, id) = defs();
    let planned = plan(3, 24, 8, &[1]);
    let whole = stretches_of(&one_piece(&planned, &[]), id).unwrap();
    let options = ChainOptions {
        cut: CutPolicy {
            chunks: exact_units::Count::new(2),
            ..CutPolicy::default()
        },
        ..ChainOptions::default()
    };
    let mem = MemPieces::new();
    let mut chain =
        PieceChain::create_on(mem.clone(), OwnerId([0x9a; 32]), 0, &[], options).unwrap();
    let mut cache = BTreeMap::new();
    for (p, _) in &planned {
        let col = column(&mut cache, p.count);
        chain
            .write_chunk(&defs, &p.head(track, id), &[col])
            .unwrap();
    }
    let pieces = chain.close().unwrap();
    assert!(pieces.len() >= 4, "{} pieces", pieces.len());
    let mut joined: Vec<StretchRow> = vec![];
    for key in mem.keys().unwrap() {
        let bytes = mem.closed(&key).unwrap().unwrap().to_vec().unwrap();
        let rows = stretches_of(&bytes, id).unwrap();
        let r = TapeReader::open(&bytes[..]).unwrap();
        let held: u64 = entries(&r, id).iter().map(|e| e.count).sum();
        let stated: u64 = rows
            .iter()
            .map(|s| s.end_item.get() - s.first_item.get())
            .sum();
        assert_eq!(stated, held, "piece {key}");
        for s in rows {
            assert!(StretchRow::merge(&mut joined, s));
        }
    }
    let span = |rows: &[StretchRow]| -> Vec<_> {
        rows.iter()
            .map(|s| (s.first_item, s.end_item, s.grid))
            .collect()
    };
    assert_eq!(span(&joined), span(&whole));
}

/// A series chunk damaged in its last bytes, which a resume keeps unread: the writer doesn't know its grid, so the
/// track states none, and the timeline reads its heads.
#[test]
fn a_damaged_chunk_a_resume_keeps_states_none() {
    let (_, _, id) = defs();
    let planned = plan(2, 2000, 8, &[]);
    let bytes = one_piece(&planned, &[]);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let cut = bytes.len() / 2;
    let kept = entries(&r, id)
        .into_iter()
        .rfind(|e| (e.offset + u64::from(e.len)) as usize + 2000 < cut)
        .unwrap();
    let mut damaged = bytes[..cut].to_vec();
    damaged[(kept.offset + u64::from(kept.len)) as usize - 8] ^= 1;
    let mut sink = MemSink::new();
    ww_tape::TapeSink::write_all(&mut sink, &damaged).unwrap();
    let (w, resumed) = TapeWriter::resume_on(sink, crate::resume::options(0)).unwrap();
    assert!(
        resumed.kept_bytes > kept.offset + u64::from(kept.len),
        "kept"
    );
    let tape = w.sink().tape();
    w.close().unwrap();
    let got = tape.to_vec().unwrap();
    let r = TapeReader::open(&got[..]).unwrap();
    assert_eq!(r.series_stretches(0, id).unwrap(), None);
    let (t, _) = r.series_timeline(0, id, period()).unwrap();
    let k = ItemNum::new(kept.first_item.get() + 1);
    let whole = TapeReader::open(&bytes[..]).unwrap();
    let (want, _) = whole.series_timeline(0, id, period()).unwrap();
    assert_eq!(t.tick(k), want.tick(k), "its head reads");
}

/// `bytes` with the first stretch row of `id` in the final index of piece 0 changed by `change`, its CRCs made good
/// again.
fn with_row(bytes: &[u8], id: TrackId, change: impl FnOnce(&mut StretchRow)) -> Vec<u8> {
    let r = TapeReader::open(bytes).unwrap();
    let p = &r.pieces()[0];
    let at = (p.start + p.close.as_ref().unwrap().0.final_index.unwrap()) as usize;
    let mut out = bytes.to_vec();
    let n = ww_tape::block_len(&out[at..]).unwrap();
    let b = &mut out[at..at + n];
    let ix = IndexBlock::read_head(b).unwrap();
    let (k, list) = ix
        .lists()
        .enumerate()
        .find(|(_, l)| l.track_id == id && l.key == ww_tape::index::ListKey::SERIES)
        .unwrap();
    let (from, len) = ix.stretches_range(&list);
    let head_end = IndexBlock::head_len(b).unwrap();
    let mut row = StretchRow::decode(b[from..from + 64].try_into().unwrap()).unwrap();
    change(&mut row);
    b[from..from + 64].copy_from_slice(&row.encode().unwrap());
    let crc = crate::range_hash::crc32c(&[&b[from..from + len]]);
    let d = ww_tape::HEADER_LEN + ww_tape::index::INDEX_FIXED_LEN + k * ww_tape::index::LIST_LEN;
    b[d + 48..d + 52].copy_from_slice(&crc.to_le_bytes());
    let crc = crate::range_hash::crc32c(&[&b[..28], &b[32..head_end]]);
    b[28..32].copy_from_slice(&crc.to_le_bytes());
    let crc = crate::range_hash::crc32c(&[&b[..n - 4]]);
    b[n - 4..].copy_from_slice(&crc.to_le_bytes());
    out
}

/// A stretch row that lies, its CRCs good: a grid moved by a tick, or a stretch cut short. The timeline doesn't take
/// a row whose ticks don't fit, and reads the head; verify refuses the piece.
#[test]
fn verify_refuses_a_stretch_row_that_lies() {
    let (_, _, id) = defs();
    let planned = plan(2, 40, 8, &[]);
    let good = one_piece(&planned, &[]);
    let want = from_every_head(&TapeReader::open(&good[..]).unwrap(), id);
    let moved = with_row(&good, id, |r| r.grid.grid_tick += 1);
    let short = with_row(&good, id, |r| {
        r.end_item = ItemNum::new(r.end_item.get() - 8);
    });
    for (name, bytes) in [("moved", moved), ("short", short)] {
        let r = TapeReader::open(&bytes[..]).unwrap();
        assert!(
            r.series_stretches(0, id).unwrap().is_some(),
            "{name}: the rows read"
        );
        let (t, errors) = r.series_timeline(0, id, period()).unwrap();
        assert!(errors.is_empty(), "{name}: {errors:?}");
        assert_eq!(t, want, "{name}");
        assert!(!r.verify(0).unwrap().holds, "{name}");
    }
}

/// Bytes that count what is read of them.
struct Counted<'a> {
    bytes: &'a [u8],
    read: std::cell::Cell<u64>,
}

impl ww_tape::ByteSource for Counted<'_> {
    type Error = ();

    fn size(&self) -> Result<u64, ()> {
        Ok(self.bytes.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ()> {
        let at = offset as usize;
        buf.copy_from_slice(self.bytes.get(at..at + buf.len()).ok_or(())?);
        self.read.set(self.read.get() + buf.len() as u64);
        Ok(())
    }
}

/// The timeline from the stretch rows is the one from the track's entries (a walk of the piece) and from every head,
/// over pieces with gaps, scale changes, lost chunks, chunks of one grid that overlap and no stretches; it reads fewer
/// bytes than the entries do. A row the timeline refuses (a new grid less than a period on) leaves the piece to its
/// entries.
#[test]
fn the_timeline_of_the_stretches_is_the_timeline_of_the_entries() {
    let (_, _, id) = defs();
    let g1 = SeriesGrid::start(0, 1_000, Magnitude::ONE);
    let milli = g1.rescaled(Magnitude::pow10(-3));
    let at = |first, grid| Planned {
        first,
        count: 8,
        grid,
    };
    let overlap = [at(0, g1), at(4, milli)];
    let one_grid = [at(0, g1), at(4, g1), at(16, g1)];
    let close = g1.tick(period(), ItemNum::new(7)).unwrap() + 1;
    let too_close = [
        at(0, g1),
        at(8, SeriesGrid::start(8, close, Magnitude::ONE)),
    ];
    // name, piece, whether it states stretches, whether the timeline reads them alone
    let mut cases: Vec<(&str, Vec<u8>, bool, bool)> = Vec::new();
    let gaps = plan(4, 40, 8, &[2]);
    cases.push(("gaps", one_piece(&gaps, &[]), true, true));
    let lost = gaps.iter().position(|(p, _)| p.first == 56).unwrap();
    cases.push(("lost", one_piece(&gaps, &[lost]), true, true));
    cases.push(("one grid", written_in(&one_grid, &[0, 1, 2]), true, true));
    cases.push(("too close", written_in(&too_close, &[0, 1]), true, false));
    cases.push(("none", written_in(&overlap, &[0, 1]), false, false));
    for (name, bytes, stated, rows_alone) in cases {
        let r = TapeReader::open(&bytes[..]).unwrap();
        assert_eq!(
            r.series_stretches(0, id).unwrap().is_some(),
            stated,
            "{name}"
        );
        // bytes a reader just opened reads for `f`
        let used = |f: &dyn Fn(&TapeReader<&Counted>)| {
            let src = Counted {
                bytes: &bytes,
                read: 0.into(),
            };
            let counted = TapeReader::open(&src).unwrap();
            let before = src.read.get();
            f(&counted);
            src.read.get() - before
        };
        let got = r.series_timeline(0, id, period()).unwrap();
        let scan = ww_tape::OpenOptions {
            medium: ww_tape::Medium::Raw,
            ..ww_tape::OpenOptions::default()
        };
        let walked = TapeReader::open_with(&bytes[..], scan).unwrap();
        let want = walked.series_timeline(0, id, period()).unwrap();
        assert_eq!(got.0, want.0, "{name}");
        assert_eq!(got.1.len(), want.1.len(), "{name}");
        if stated {
            assert!(r.verify(0).unwrap().holds, "{name}");
        }
        if rows_alone {
            assert_eq!(got.0, from_every_head(&r, id), "{name}");
            assert!(got.1.is_empty(), "{name}");
            let timeline = used(&|c| drop(c.series_timeline(0, id, period()).unwrap()));
            let rows = used(&|c| drop(c.series_stretches(0, id).unwrap()));
            assert_eq!(
                timeline, rows,
                "{name}: the timeline reads the stretch rows only"
            );
        } else if stated {
            assert!(!got.1.is_empty(), "{name}: the entries refuse a chunk");
        }
    }
}
