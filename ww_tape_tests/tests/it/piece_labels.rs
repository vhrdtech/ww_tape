//! Piece files named with a label after the seq (`00000001-2026-12-11.wwt`): a chain written with labels resumes,
//! removes pieces, is followed and read; names without a label read as before; a bad label is refused.

use std::error::Error;
use std::path::Path;

use ww_tape::piece::{ChainLink, check_chain};
use ww_tape::{ChainOptions, CutPolicy, OwnerId, PieceChain, PieceTapes, TapeReader};
use ww_tape_fs::chain::{LABEL_BYTES_MAX_DEFAULT, PieceFile, piece_files};
use ww_tape_fs::follow::{ChainFollower, FollowOptions};
use ww_tape_fs::{FilePieces, FsError, LabelRefused};

use crate::definitions::base_defs;
use crate::pieces::{chunk, column, scratch};

const OWNER: OwnerId = OwnerId([0xe1; 32]);
const DAYS: [&str; 4] = ["2026-12-09", "2026-12-10", "2026-12-11", "2026-12-12"];

fn options() -> ChainOptions {
    ChainOptions {
        cut: CutPolicy {
            bytes: exact_units::Bytes::new(1 << 30), // only the cuts the test asks for
            ..CutPolicy::default()
        },
        tapes: PieceTapes::Each,
        ..ChainOptions::default()
    }
}

fn names(dir: &Path) -> Vec<String> {
    piece_files(dir)
        .unwrap()
        .iter()
        .map(|f| f.path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect()
}

/// A chain of one piece per day, each named by its day; chunks `k` from `from`, `per` of them per piece.
fn write_days(dir: &Path, days: &[&str], from: u64, per: u64) -> Result<(), Box<dyn Error>> {
    let mut files = FilePieces::new(dir);
    files.set_next_label(Some(days[0]))?;
    let mut chain = PieceChain::create_on(files, OWNER, 0, &[], options())?;
    for (i, day) in days.iter().enumerate() {
        if i > 0 {
            chain.store_mut().set_next_label(Some(day))?;
            chain.cut_now(base_defs())?;
        }
        for k in 0..per {
            let (head, starts) = chunk(0, from + i as u64 * per + k);
            chain.write_chunk(base_defs(), &head, &column(&starts))?;
        }
    }
    chain.close()?;
    Ok(())
}

fn read_all(dir: &Path) -> Result<(), Box<dyn Error>> {
    let mut summaries = Vec::new();
    for f in piece_files(dir)? {
        let reader = TapeReader::open(ww_tape_fs::FileSource::open(&f.path)?)?;
        summaries.extend((0..reader.pieces().len()).filter_map(|i| reader.summary(i).unwrap()));
    }
    let report = check_chain(&summaries);
    assert!(report.links.iter().all(|l| *l == ChainLink::Linked));
    Ok(())
}

#[test]
fn pieces_are_named_by_seq_and_label_and_read() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_named");
    write_days(&dir, &DAYS, 0, 3)?;
    assert_eq!(
        names(&dir),
        [
            "00000000-2026-12-09.wwt",
            "00000001-2026-12-10.wwt",
            "00000002-2026-12-11.wwt",
            "00000003-2026-12-12.wwt",
        ]
    );
    let files = piece_files(&dir)?;
    assert_eq!(files[2].seq, 2);
    assert_eq!(files[2].label.as_deref(), Some("2026-12-11"));
    read_all(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn a_label_is_for_one_piece_only() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_once");
    let mut chain = PieceChain::create_on(FilePieces::new(&dir), OWNER, 0, &[], options())?;
    chain.store_mut().set_next_label(Some("a"))?;
    chain.cut_now(base_defs())?;
    chain.cut_now(base_defs())?;
    chain.close()?;
    assert_eq!(
        names(&dir),
        ["00000000.wwt", "00000001-a.wwt", "00000002.wwt"]
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn a_labelled_chain_resumes_removes_pieces_and_goes_on() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_resume");
    write_days(&dir, &DAYS[..3], 0, 3)?;

    let (mut chain, _) = ww_tape_fs::chain::resume(&dir, OWNER, 0, options())?;
    assert_eq!(chain.closed().len(), 2);
    chain.remove(&[0])?; // the oldest day goes with its labelled name
    assert_eq!(
        names(&dir),
        ["00000001-2026-12-10.wwt", "00000002-2026-12-11.wwt"]
    );
    chain.store_mut().set_next_label(Some(DAYS[3]))?;
    chain.cut_now(base_defs())?;
    let (head, starts) = chunk(0, 9);
    chain.write_chunk(base_defs(), &head, &column(&starts))?;
    chain.close()?;
    assert_eq!(
        names(&dir),
        [
            "00000001-2026-12-10.wwt",
            "00000002-2026-12-11.wwt",
            "00000003-2026-12-12.wwt",
        ]
    );
    read_all(&dir)?;

    // a resume that finds the lowest piece labelled
    let (chain, _) = ww_tape_fs::chain::resume(&dir, OWNER, 0, options())?;
    assert_eq!(chain.seq(), 3); // the last piece goes on after its close
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn names_with_and_without_a_label_mix_and_a_follower_reads_them() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_mixed");
    let mut chain = PieceChain::create_on(FilePieces::new(&dir), OWNER, 0, &[], options())?;
    for k in 0..2 {
        let (head, starts) = chunk(0, k);
        chain.write_chunk(base_defs(), &head, &column(&starts))?;
    }
    chain.store_mut().set_next_label(Some("2026-12-12"))?;
    chain.cut_now(base_defs())?;
    let (head, starts) = chunk(0, 2);
    chain.write_chunk(base_defs(), &head, &column(&starts))?;
    chain.close()?;
    assert_eq!(names(&dir), ["00000000.wwt", "00000001-2026-12-12.wwt"]);
    read_all(&dir)?;

    let mut follower = ChainFollower::new(&dir, FollowOptions::default())?;
    let mut blocks = 0;
    while follower.try_next()?.is_some() {
        blocks += 1;
    }
    assert!(blocks > 0);
    assert_eq!(follower.piece(), Some(1));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn a_piece_of_a_seq_that_is_there_under_another_label_is_refused() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_exists");
    std::fs::write(dir.join("00000001-old.wwt"), b"x")?;
    let mut files = FilePieces::new(&dir);
    files.set_next_label(Some("new"))?;
    use ww_tape::PieceStore;
    assert!(matches!(files.create(&1), Err(FsError::Exists(_))));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn names_that_are_not_pieces_are_passed_over() -> Result<(), Box<dyn Error>> {
    let dir = scratch("labels_other");
    for name in [
        "1-x.wwt",
        "00000001-.wwt",
        "00000001x.wwt",
        "00000001-a.txt",
        "-a.wwt",
        "00000002-ok.wwt",
    ] {
        std::fs::write(dir.join(name), b"x")?;
    }
    assert_eq!(
        piece_files(&dir)?,
        [PieceFile {
            seq: 2,
            label: Some("ok".into()),
            path: dir.join("00000002-ok.wwt")
        }]
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn a_bad_label_is_refused_with_a_typed_error() {
    let mut files = FilePieces::new(Path::new("/nonexistent"));
    let why = |files: &mut FilePieces, label: &str| match files.set_next_label(Some(label)) {
        Err(FsError::Label { why, .. }) => why,
        other => panic!("{label:?}: {other:?}"),
    };
    assert_eq!(why(&mut files, ""), LabelRefused::Empty);
    assert_eq!(why(&mut files, "a/b"), LabelRefused::Char('/'));
    assert_eq!(why(&mut files, "a\\b"), LabelRefused::Char('\\'));
    assert_eq!(why(&mut files, "a\0b"), LabelRefused::Char('\0'));
    assert_eq!(why(&mut files, "a\nb"), LabelRefused::Char('\n'));
    assert_eq!(why(&mut files, "../x"), LabelRefused::Char('/'));
    let long = "x".repeat(LABEL_BYTES_MAX_DEFAULT + 1);
    assert_eq!(
        why(&mut files, &long),
        LabelRefused::TooLong {
            len: LABEL_BYTES_MAX_DEFAULT + 1,
            max: LABEL_BYTES_MAX_DEFAULT
        }
    );
    assert!(
        files
            .set_next_label(Some(&long[..LABEL_BYTES_MAX_DEFAULT]))
            .is_ok()
    );
    // the max is a setting
    let mut small = FilePieces::new(Path::new("/nonexistent")).with_label_bytes_max(3);
    assert!(small.set_next_label(Some("abc")).is_ok());
    assert_eq!(
        why(&mut small, "abcd"),
        LabelRefused::TooLong { len: 4, max: 3 }
    );
    // a refusal keeps the label set before
    assert_eq!(small.next_label(), Some("abc"));
    assert_eq!(
        small.set_next_label(Some("a/b")).unwrap_err().to_string(),
        "piece label \"a/b\": '/' is not allowed in a file name"
    );
}
