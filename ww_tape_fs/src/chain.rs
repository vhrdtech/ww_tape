//! Chains of piece files in a directory.

use std::io;
use std::path::{Path, PathBuf};

use ww_tape::writer::{Resumed, WriteError};
use ww_tape::{ChainOptions, OwnerId, PieceChain, PieceStore, PieceTapes, TrackStart};

use crate::sink::{FilePieces, FsError, LabelRefused, io_err, none_at};

/// Name of piece `seq` in its chain's directory: the sequence number in 8 digits, so names sort in chain order.
pub fn piece_name(seq: u64) -> String {
    format!("{seq:08}.wwt")
}

/// Longest label, in bytes, [FilePieces::set_next_label] takes unless [FilePieces::label_bytes_max] says otherwise.
pub const LABEL_BYTES_MAX_DEFAULT: usize = 64;

/// Longest label a piece file's name may hold for a chain to read it: a file name is 255 bytes at most on the common
/// file systems, less the seq, the dash and `.wwt`.
pub const LABEL_BYTES_READ_MAX: usize = 242;

/// Name of piece `seq` with `label` after the seq: `00000042-2026-12-12.wwt`. The label is not checked here
/// ([check_label]); without one the name is [piece_name].
pub fn piece_name_labelled(seq: u64, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{seq:08}-{label}.wwt"),
        None => piece_name(seq),
    }
}

/// What a label of a piece file's name must be: not empty, at most `max` bytes, and without a path separator
/// (`/`, `\`), a character Windows refuses in a name (`:*?"<>|`) or a control character.
pub fn check_label(label: &str, max: usize) -> Result<(), FsError> {
    let refused = if label.is_empty() {
        Some(LabelRefused::Empty)
    } else if label.len() > max {
        Some(LabelRefused::TooLong {
            len: label.len(),
            max,
        })
    } else {
        label
            .chars()
            .find(|c| c.is_control() || "/\\:*?\"<>|".contains(*c))
            .map(LabelRefused::Char)
    };
    match refused {
        Some(why) => Err(FsError::Label {
            label: label.to_owned(),
            why,
        }),
        None => Ok(()),
    }
}

/// The seq and the label a piece file's name gives: [piece_name] or [piece_name_labelled] of them, nothing else.
pub fn parse_piece_name(name: &str) -> Option<(u64, Option<&str>)> {
    let stem = name.strip_suffix(".wwt")?;
    let (digits, label) = match stem.split_once('-') {
        Some((digits, label)) => (digits, Some(label)),
        None => (stem, None),
    };
    let seq: u64 = digits.parse().ok()?;
    if format!("{seq:08}") != digits {
        return None;
    }
    if let Some(label) = label {
        check_label(label, LABEL_BYTES_READ_MAX).ok()?;
    }
    Some((seq, label))
}

/// A piece file of a chain's directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceFile {
    pub seq: u64,
    /// What follows the seq in the file's name, None for a name without one.
    pub label: Option<String>,
    pub path: PathBuf,
}

/// The piece files of the chain in `dir`, by seq (and by name for one seq). A directory that is missing has none;
/// names of another shape are passed over.
pub fn piece_files(dir: &Path) -> Result<Vec<PieceFile>, FsError> {
    list(dir).map_err(io_err("listing the chain's directory", dir))
}

pub(crate) fn list(dir: &Path) -> io::Result<Vec<PieceFile>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some((seq, label)) = name.to_str().and_then(parse_piece_name) else {
            continue;
        };
        files.push(PieceFile {
            seq,
            label: label.map(str::to_owned),
            path: entry.path(),
        });
    }
    files.sort_by(|a, b| (a.seq, &a.path).cmp(&(b.seq, &b.path)));
    Ok(files)
}

/// Start chain `chain` of `owner` in `dir` (which must exist; with [PieceTapes::One] the file to create) with its
/// first piece, see [PieceChain::create_on].
pub fn create(
    dir: &Path,
    owner: OwnerId,
    chain: u64,
    tracks: &[TrackStart],
    options: ChainOptions,
) -> Result<PieceChain<FilePieces>, WriteError<FsError>> {
    PieceChain::create_on(files_at(dir, &options), owner, chain, tracks, options)
}

/// Reopen chain `chain` of `owner` in `dir` (with [PieceTapes::One] the file) after a crash, see
/// [PieceChain::resume_on]: from the lowest piece file there, past pieces removed on purpose.
///
/// A chain that isn't there, `dir` missing or without a piece file, is [FsError::NoPiece] naming `dir`, told apart
/// from a failure.
pub fn resume(
    dir: &Path,
    owner: OwnerId,
    chain: u64,
    options: ChainOptions,
) -> Result<(PieceChain<FilePieces>, Resumed), WriteError<FsError>> {
    let files = files_at(dir, &options);
    let none = match options.tapes {
        PieceTapes::Each => files
            .first_from(0)
            .map_err(|error| WriteError::Sink {
                what: "opening a chain to resume",
                error,
            })?
            .is_none(),
        PieceTapes::One => none_at(&files.path_of(0)),
    };
    if none {
        return Err(WriteError::Sink {
            what: "opening a chain to resume",
            error: FsError::NoPiece(dir.to_path_buf()),
        });
    }
    PieceChain::resume_on(files, owner, chain, options)
}

/// The piece files of a chain at `path`: a directory, or with [PieceTapes::One] the file.
fn files_at(path: &Path, options: &ChainOptions) -> FilePieces {
    match options.tapes {
        PieceTapes::Each => FilePieces::new(path),
        PieceTapes::One => FilePieces::file(path),
    }
}
