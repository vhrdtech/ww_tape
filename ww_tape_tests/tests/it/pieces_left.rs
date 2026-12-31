//! Piece files a removal could not delete ([PieceChain::remove], [ww_tape::PiecesLeft]): the chain writes on, the
//! next removal deletes them, and a resume finds them without naming them again. A read-only directory refuses the
//! deletes.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::chain_removal::{defs, files_of, linked, options, report, write};
use ww_tape::piece::ChainLink;
use ww_tape::{OwnerId, PieceChain, PieceTapes};
use ww_tape_fs::{FilePieces, FsError};

const OWNER: OwnerId = OwnerId([0x4c; 32]);

/// Gives `dir` its mode 0755 back when dropped, also when a test fails, so the next run can clear it.
pub(crate) struct ReadOnly(PathBuf);

impl ReadOnly {
    /// `dir` made read-only (mode 0555); None, after a note, when a file can still be made in it: the user is root,
    /// or the file system ignores the mode. The test is skipped then.
    #[expect(clippy::print_stderr, reason = "a skipped test says so in its output")]
    pub(crate) fn of(dir: &Path) -> Option<Self> {
        let guard = Self(dir.to_path_buf());
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = dir.join("probe");
        if std::fs::File::create(&probe).is_ok() {
            std::fs::remove_file(&probe).unwrap();
            eprintln!(
                "skipped: {} takes new files at mode 0555 (root, or a file system without modes)",
                dir.display()
            );
            return None;
        }
        Some(guard)
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// The sequence numbers of `pieces`.
pub(crate) fn seqs<K>(pieces: &[ww_tape::ChainPiece<K>]) -> Vec<u64> {
    pieces
        .iter()
        .filter_map(|p| p.piece.ident)
        .map(|i| i.seq)
        .collect()
}

/// The piece file names in `dir`, by sequence number.
fn on_disk(dir: &Path) -> Vec<u64> {
    ww_tape_fs::chain::piece_files(dir)
        .unwrap()
        .iter()
        .map(|f| f.seq)
        .collect()
}

/// A chain of piece files at piece 4 after 9 chunks, pieces 0..4 closed.
fn chain_at_four(dir: &Path) -> PieceChain<FilePieces> {
    let mut c = ww_tape_fs::chain::create(dir, OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    write(&mut c, &defs(), 0, 9);
    assert_eq!(c.seq(), 4);
    c
}

/// The piece's delete refused for its directory's mode.
fn refused_delete(e: &FsError) -> bool {
    matches!(e, FsError::Io { error, .. } if error.kind() == std::io::ErrorKind::PermissionDenied)
}

/// A removal in a read-only directory names the pieces it could not delete and the chain writes on; once the
/// directory is writable again, the next removal, of no pieces, deletes them without naming them again.
#[test]
fn a_failed_delete_leaves_the_chain_writing() {
    let dir = crate::pieces::scratch("left_writing");
    let mut c = chain_at_four(&dir);
    let Some(ro) = ReadOnly::of(&dir) else {
        return;
    };
    // --8<-- [start:left]
    // piece 1 and 2 are named in piece 4, but their files stay: the chain writes on
    let left = c.remove(&[1, 2]).unwrap().expect("the deletes are refused");
    assert_eq!(seqs(&left.pieces), [1, 2]);
    assert!(refused_delete(&left.error), "{:?}", left.error);
    assert_eq!(seqs(c.left()), [1, 2]);
    assert_eq!(seqs(c.closed()), [0, 3]);
    write(&mut c, &defs(), 9, 10);
    // --8<-- [end:left]
    // naming a piece left again writes no second row
    let current = std::fs::read(dir.join(ww_tape_fs::piece_name(4))).unwrap();
    let again = c.remove(&[2]).unwrap().expect("still refused");
    assert_eq!(seqs(&again.pieces), [1, 2]);
    assert_eq!(
        std::fs::read(dir.join(ww_tape_fs::piece_name(4))).unwrap(),
        current
    );
    assert_eq!(on_disk(&dir), [0, 1, 2, 3, 4]);

    drop(ro);
    // --8<-- [start:retry]
    assert!(c.remove(&[]).unwrap().is_none());
    assert_eq!(seqs(c.left()), Vec::<u64>::new());
    // --8<-- [end:retry]
    assert_eq!(on_disk(&dir), [0, 3, 4]);
    assert_eq!(
        std::fs::read(dir.join(ww_tape_fs::piece_name(4))).unwrap(),
        current
    );
    write(&mut c, &defs(), 10, 13);
    c.close().unwrap();
    let r = report(&files_of(&dir));
    assert_eq!(r.links[0], ChainLink::Removed { pieces: 2 });
    assert_eq!(
        r.removed
            .iter()
            .flat_map(|h| h.first..=h.last)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    linked(&r);
    assert!(r.is_whole(), "{r:?}");
}

/// Pieces left by a failed delete across a reopen: the resume finds the pieces a row names as left, not as closed,
/// and resumes as if they were deleted; the next removal deletes them without naming them again. Pieces before every
/// piece that stays have no row, and read as closed again.
#[test]
fn a_resume_finds_the_pieces_left() {
    let dir = crate::pieces::scratch("left_resume");
    let mut c = chain_at_four(&dir);
    let Some(ro) = ReadOnly::of(&dir) else {
        return;
    };
    // piece 0 goes as a head cut, pieces 2 and 3 with rows: every delete is refused
    let left = c
        .remove(&[0, 2, 3])
        .unwrap()
        .expect("the deletes are refused");
    assert_eq!(seqs(&left.pieces), [0, 2, 3]);
    write(&mut c, &defs(), 9, 10);
    drop(c);
    drop(ro);

    let each = options(PieceTapes::Each);
    let (mut c, _) = ww_tape_fs::chain::resume(&dir, OWNER, 0, each.clone()).unwrap();
    assert_eq!(c.seq(), 4);
    assert_eq!(seqs(c.closed()), [0, 1]);
    assert_eq!(seqs(c.left()), [2, 3]);
    let current = std::fs::read(dir.join(ww_tape_fs::piece_name(4))).unwrap();
    assert!(c.remove(&[0]).unwrap().is_none());
    assert_eq!(on_disk(&dir), [1, 4]);
    assert_eq!(
        std::fs::read(dir.join(ww_tape_fs::piece_name(4))).unwrap(),
        current,
        "no second row"
    );
    write(&mut c, &defs(), 10, 13);
    c.close().unwrap();
    let r = report(&files_of(&dir));
    assert!(r.head_cut);
    assert_eq!(r.links[0], ChainLink::Removed { pieces: 2 });
    linked(&r);

    // the chain resumes the same with the pieces gone
    let (c, _) = ww_tape_fs::chain::resume(&dir, OWNER, 0, each).unwrap();
    assert_eq!(seqs(c.left()), Vec::<u64>::new());
    assert_eq!(seqs(c.closed()), [1, 4, 5]);
}

/// A resume with every piece left still there reads the chain as the one written without them: the same pieces
/// closed, the same piece and numbers resumed.
#[test]
fn a_resume_over_pieces_left_matches_one_over_their_hole() {
    let dir = crate::pieces::scratch("left_match");
    let mut c = chain_at_four(&dir);
    let Some(ro) = ReadOnly::of(&dir) else {
        return;
    };
    _ = c.remove(&[1, 2]).unwrap().expect("the deletes are refused");
    drop(c);
    drop(ro);
    let each = options(PieceTapes::Each);
    let (left, with) = ww_tape_fs::chain::resume(&dir, OWNER, 0, each.clone()).unwrap();
    let closed = seqs(left.closed());
    drop(left);
    for seq in [1, 2] {
        std::fs::remove_file(dir.join(ww_tape_fs::piece_name(seq))).unwrap();
    }
    let (gone, without) = ww_tape_fs::chain::resume(&dir, OWNER, 0, each).unwrap();
    assert_eq!(closed, seqs(gone.closed()));
    assert_eq!(with, without);
}
