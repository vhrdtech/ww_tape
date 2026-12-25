//! Tapes of an older format version are refused, never read with this version's layout (FMT-28).
//!
//! The goldens of every version below [ww_tape::VERSION] stay in git as fixtures: real tapes their release wrote.

use std::path::{Path, PathBuf};

use shrink_wrap::prelude::*;
use ww_tape::reader::ReadError;
use ww_tape::writer::WriteError;
use ww_tape::{ChainOptions, MemSink, OwnerId, PieceTapes, TapeReader, TapeWriter, WriterOptions};

/// The golden directories of ww_tape and ww_tape_summary.
fn golden_dirs() -> [PathBuf; 2] {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    [
        root.join("ww_tape/golden"),
        root.join("ww_tape_summary/golden"),
    ]
}

/// `e` is [ReadError::Version] naming `found`.
fn is_version<E: std::fmt::Debug>(e: &ReadError<E>, found: u8) -> bool {
    matches!(e, ReadError::Version { found: f, .. } if *f == found)
}

/// The tape `bytes` of format version `version` is refused: the reader lists each piece as of that version and
/// refuses its lookups, verify and chain; a writer and a chain refuse to resume it.
fn refused(bytes: &[u8], version: u8, name: &str) {
    let r = TapeReader::open(bytes).unwrap_or_else(|e| panic!("{name}: open: {e:?}"));
    assert!(!r.pieces().is_empty(), "{name}: no piece");
    for (i, p) in r.pieces().iter().enumerate() {
        assert_eq!(p.version, Some(version), "{name} piece {i}");
        let e = r.entries(i).expect_err(name);
        assert!(is_version(&e, version), "{name} piece {i} entries: {e:?}");
        let e = r.verify(i).expect_err(name);
        assert!(is_version(&e, version), "{name} piece {i} verify: {e:?}");
        let e = r.head(i).expect_err(name);
        assert!(is_version(&e, version), "{name} piece {i} head: {e:?}");
    }
    let e = r.chain().expect_err(name);
    assert!(is_version(&e, version), "{name} chain: {e:?}");

    let mut sink = MemSink::new();
    ww_tape::TapeSink::write_all(&mut sink, bytes).unwrap();
    match TapeWriter::resume_on(sink, WriterOptions::default()) {
        Err(WriteError::Read(e)) if is_version(&e, version) => {}
        r => panic!("{name}: a writer resumed it: {:?}", r.err()),
    }

    let dir = crate::pieces::scratch(&format!("old_{name}"));
    let file = dir.join("tape.wwt");
    std::fs::write(&file, bytes).unwrap();
    match ww_tape_fs::check::verify_each(&[&file]).pop() {
        Some(Err(e)) if is_version(&e, version) => {}
        r => panic!("{name}: verified: {r:?}"),
    }
    match ww_tape_fs::writer::resume(&file, WriterOptions::default()) {
        Err(WriteError::Read(e)) if is_version(&e, version) => {}
        r => panic!("{name}: a file writer resumed it: {:?}", r.err()),
    }
    let options = ChainOptions {
        tapes: PieceTapes::One,
        ..ChainOptions::default()
    };
    match ww_tape_fs::chain::resume(&file, OwnerId([1; 32]), 0, options) {
        Err(WriteError::Read(e)) if is_version(&e, version) => {}
        r => panic!("{name}: a chain resumed it: {:?}", r.err()),
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every golden of a version below this crate's is refused; version 1's are among them, and none is newer.
#[test]
fn goldens_of_older_versions_are_refused() {
    let mut versions = std::collections::BTreeSet::new();
    for dir in golden_dirs() {
        for (path, version) in ww_tape_golden::goldens(&dir) {
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            assert!(
                version <= ww_tape::VERSION,
                "{name}: a golden newer than ww_tape::VERSION"
            );
            if version == ww_tape::VERSION {
                continue;
            }
            versions.insert(version);
            let text = std::fs::read_to_string(&path).unwrap();
            refused(
                &ww_tape_golden::blocks(&text, &ww_tape::MAGIC),
                version,
                &name,
            );
        }
    }
    assert!(
        versions.contains(&1),
        "the goldens of format version 1 are kept as fixtures: {versions:?}"
    );
}

/// Every golden of this format version from an older wire line reads: its definitions are whole and its clocks have no
/// owner, which [ww_tape::ClockDef] states from `w2.1` on.
#[test]
fn goldens_of_older_wire_lines_read() {
    let now = (ww_tape::WIRE.line.0, ww_tape::WIRE.revision.0);
    let (mut tapes, mut clocks) = (0, 0);
    for dir in golden_dirs() {
        for (path, version) in ww_tape_golden::goldens(&dir) {
            let file = path.file_name().unwrap().to_str().unwrap();
            let wire = ww_tape_golden::Parts::of(file).unwrap().wire;
            if version != ww_tape::VERSION || wire.unwrap_or((2, 0)) >= now {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let bytes = ww_tape_golden::blocks(&text, &ww_tape::MAGIC);
            // bare blocks (chunks, columns) are no tape
            let Ok(r) = TapeReader::open(&bytes[..]) else {
                continue;
            };
            for i in 0..r.pieces().len() {
                let Ok(defs) = r.definitions_at(i, u64::MAX) else {
                    continue;
                };
                tapes += 1;
                for item in defs.items() {
                    let d = ww_tape::Describe::from_ww_bytes(&item)
                        .unwrap_or_else(|e| panic!("{file} piece {i}: {e:?}"));
                    if let ww_tape::Describe::Clock(c) = d {
                        clocks += 1;
                        assert_eq!(c.owner, [0; 32], "{file} piece {i}");
                        assert_eq!(defs.clock_number(c.key, [0; 32]), Some(c.number));
                        assert_eq!(defs.clock_number(c.key, [1; 32]), None);
                    }
                }
            }
        }
    }
    assert!(
        tapes >= 10 && clocks >= 10,
        "{tapes} pieces, {clocks} clocks"
    );
}

/// The definitions as a reader on wire `w2.0` knows them: a clock's origins up to Epoch, and a clock without an owner.
mod w2_0 {
    use shrink_wrap::prelude::*;
    use ww_tape::{ClockKey, ClockNum, ClockRate, ClockResolution, Producer, TrackDef};

    #[derive_shrink_wrap(derive(Debug), ww_repr = u4)]
    pub(super) enum Describe<'i> {
        Producer(Producer<'i>),
        Track(TrackDef<'i>),
        Bundle {
            hash: RefVec<'i, u8>,
            bytes: RefVec<'i, u8>,
        },
        Clock(ClockDef<'i>),
    }

    #[derive_shrink_wrap(derive(Debug))]
    pub(super) struct ClockDef<'i> {
        pub(super) number: ClockNum,
        pub(super) key: ClockKey,
        pub(super) rate: ClockRate,
        pub(super) resolution: ClockResolution,
        pub(super) origin: ClockOrigin,
        pub(super) label: &'i str,
    }

    #[derive_shrink_wrap(borrowed, derive(Debug, PartialEq, Eq, Clone, Copy), ww_repr = u4)]
    pub(super) enum ClockOrigin {
        Free,
        Boot,
        UnixEpoch,
        MediaStart,
        SessionStart,
        Epoch,
    }
}

/// The clock definitions of every piece of the golden `path`, encoded; none of a golden that is no tape.
fn golden_clocks(path: &Path) -> Vec<Vec<u8>> {
    let text = std::fs::read_to_string(path).unwrap();
    let bytes = ww_tape_golden::blocks(&text, &ww_tape::MAGIC);
    let Ok(r) = TapeReader::open(&bytes[..]) else {
        return vec![];
    };
    (0..r.pieces().len())
        .filter_map(|i| r.definitions_at(i, u64::MAX).ok())
        .flat_map(|defs| defs.items())
        .filter(|item| {
            matches!(
                ww_tape::Describe::from_ww_bytes(item),
                Ok(ww_tape::Describe::Clock(_))
            )
        })
        .collect()
}

/// A reader on wire `w2.0` is not refused a tape with an order clock (TRACK-18): it sees an origin it doesn't know and
/// the filler as a rate, 1 tick a second. Its types here read every clock of the goldens that release wrote as today's
/// types do.
#[test]
fn a_reader_of_w2_0_sees_an_order_clock_as_an_unknown_origin_with_a_rate() {
    let dir = &golden_dirs()[0];
    let old = |item: &[u8]| match w2_0::Describe::from_ww_bytes(item) {
        Ok(w2_0::Describe::Clock(c)) => (c.number, c.key, c.rate, c.resolution, c.origin),
        other => panic!("a clock reads as one: {other:?}"),
    };
    let clocks = golden_clocks(&dir.join("v2-w2.1-order.hex"));
    assert_eq!(clocks.len(), 2, "a clock in each piece");
    for item in &clocks {
        let (_, _, rate, resolution, origin) = old(item);
        assert_eq!(origin, w2_0::ClockOrigin::Unknown(6));
        assert_eq!(rate, exact_units::Magnitude::ONE.into());
        assert_eq!(resolution, exact_units::Magnitude::ONE.into());
    }
    let mut released = 0;
    for (path, version) in ww_tape_golden::goldens(dir) {
        let file = path.file_name().unwrap().to_str().unwrap();
        if version != ww_tape::VERSION || ww_tape_golden::Parts::of(file).unwrap().wire.is_some() {
            continue;
        }
        for item in golden_clocks(&path) {
            let Ok(ww_tape::Describe::Clock(c)) = ww_tape::Describe::from_ww_bytes(&item) else {
                panic!("{file}: a clock");
            };
            let (number, key, rate, resolution, origin) = old(&item);
            assert_eq!((number, key), (c.number, c.key), "{file}");
            assert_eq!((rate, resolution), (c.rate, c.resolution), "{file}");
            assert_eq!(format!("{origin:?}"), format!("{:?}", c.origin), "{file}");
            released += 1;
        }
    }
    assert!(released >= 5, "{released} clocks of released goldens");
}

/// Every file in `dir` and its subdirectories, sorted.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            out.extend(files_in(&path));
        } else {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// The tapes earlier releases wrote (`data/`, all of format version 1): ww_tape 0.20.0's, the pieces before head copies
/// and before removed rows, and a chain of another close layout. Each is refused.
#[test]
fn tapes_of_earlier_releases_are_refused() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/data");
    let files = files_in(&dir);
    assert_eq!(files.len(), 7, "{files:?}");
    for path in files {
        let name = path
            .strip_prefix(&dir)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('/', "_");
        refused(&std::fs::read(&path).unwrap(), 1, &name);
    }
}
