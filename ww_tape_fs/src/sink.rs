//! Piece files: [FileSink], [FilePieces] and [FileSource].

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ww_tape::reader::ByteSource;
use ww_tape::sink::{BaseRefused, PieceStore, TapeSink, check_base};

use crate::chain::{LABEL_BYTES_MAX_DEFAULT, check_label, piece_files, piece_name_labelled};
use crate::lock::{self, FsWarning, Locked, Open};
use crate::positional::{read_file_at, write_file_at};

/// Why a [FileSink], [FilePieces] or [FileSource] failed or refused.
///
/// Its text names the file, what was done and the kind of failure or refusal once: `x.wwt: locked by another writer`;
/// the system's error of [FsError::Io] is its [source](core::error::Error::source).
#[derive(Debug)]
#[non_exhaustive]
pub enum FsError {
    /// Opening, writing, syncing or reading `path` failed, with what was being done; its text ends with the
    /// error's [kind](io::Error::kind), the system's error is its source.
    Io {
        what: &'static str,
        path: PathBuf,
        error: io::Error,
    },
    /// A new file that is already there, closed, unclosed or empty.
    Exists(PathBuf),
    /// Another writer holds the file: one writer per file ([ww_tape::sink]).
    Locked(PathBuf),
    /// A name a file sink doesn't write or lock through: a directory, a FIFO or a socket.
    NotAFile(PathBuf),
    /// A piece start [check_base] refused for the file at `path`.
    Base { path: PathBuf, refused: BaseRefused },
    /// Nothing to resume at `path`: no file there, or a chain's directory that is missing or holds no first piece.
    NoPiece(PathBuf),
    /// The file system of `path` takes no writes ([io::ErrorKind::ReadOnlyFilesystem]): a read-only mount or medium.
    /// Read the file with [crate::FileSource] instead.
    ReadOnly(PathBuf),
    /// The front of the file of a chain whose pieces are all in one ([ww_tape::PieceTapes::One]) at `path` is not
    /// freed: a file keeps every byte ([ww_tape::PieceStore::drop_front]).
    Whole(PathBuf),
    /// The file at `path` is mapped ([crate::mapped]) and Windows refuses to cut a mapped file
    /// (`ERROR_USER_MAPPED_FILE`). A resume writes on past the torn end where the layout has gaps
    /// ([ww_tape::Resumed::padded_to]); else it cuts it once every mapping of the file, in any process, is gone.
    Mapped(PathBuf),
    /// A label for a piece file's name that [crate::chain::check_label] refuses.
    Label { label: String, why: LabelRefused },
}

/// Why a label of a piece file's name is refused ([FsError::Label]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LabelRefused {
    /// The label is empty: a name without one has no label.
    Empty,
    /// The label is `len` bytes, past the `max` of [FilePieces::label_bytes_max].
    TooLong { len: usize, max: usize },
    /// The label holds a path separator, a control character or one Windows refuses in a file name.
    Char(char),
}

impl core::fmt::Display for LabelRefused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Empty => write!(f, "empty"),
            Self::TooLong { len, max } => write!(f, "{len} bytes, at most {max}"),
            Self::Char(c) => write!(f, "{c:?} is not allowed in a file name"),
        }
    }
}

impl core::fmt::Display for FsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io { what, path, error } => {
                write!(f, "{}: {what}: {}", path.display(), error.kind())
            }
            Self::Exists(p) => write!(f, "{}: already exists", p.display()),
            Self::Locked(p) => write!(f, "{}: locked by another writer", p.display()),
            Self::NotAFile(p) => write!(f, "{}: not a regular file", p.display()),
            Self::NoPiece(p) => write!(f, "{}: no piece to resume", p.display()),
            Self::ReadOnly(p) => write!(f, "{}: on a read-only file system", p.display()),
            Self::Mapped(p) => write!(f, "{}: mapped by a reader, not cut", p.display()),
            Self::Label { label, why } => write!(f, "piece label {label:?}: {why}"),
            Self::Whole(p) => write!(
                f,
                "{}: a file keeps every byte, its front is not freed",
                p.display()
            ),
            Self::Base { path, refused } => {
                write!(
                    f,
                    "{}: a piece can't start there: {refused}",
                    path.display()
                )
            }
        }
    }
}

impl core::error::Error for FsError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// An [FsError::Io] of `what` on `path`, [FsError::ReadOnly] when its file system takes no writes, or
/// [FsError::Mapped] when Windows refuses to cut a mapped file.
pub(crate) fn io_err(what: &'static str, path: &Path) -> impl FnOnce(io::Error) -> FsError {
    /// `ERROR_USER_MAPPED_FILE`
    const USER_MAPPED_FILE: i32 = 1224;
    move |error| match error.kind() {
        io::ErrorKind::ReadOnlyFilesystem => FsError::ReadOnly(path.to_path_buf()),
        _ if cfg!(windows) && error.raw_os_error() == Some(USER_MAPPED_FILE) => {
            FsError::Mapped(path.to_path_buf())
        }
        _ => FsError::Io {
            what,
            path: path.to_path_buf(),
            error,
        },
    }
}

/// `offset` in a piece starting at `base`, from the start of the file.
fn file_offset(base: u64, offset: u64) -> io::Result<u64> {
    base.checked_add(offset)
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
}

/// A file of one piece or of pieces back to back, written under its own name from the start and appended to.
///
/// Whether the piece is open, closed or torn is read from its bytes (its close and tail), never from its name.
pub struct FileSink {
    file: Locked,
    path: PathBuf,
    /// Where the piece being written starts in the file
    base: u64,
    /// The file holds pieces back to back ([TapeSink::holds_pieces])
    pieces: bool,
    /// Set when the file is on a network or user-space file system
    warning: Option<FsWarning>,
}

impl FileSink {
    /// A new file of one piece at `path`, created exclusively: [FsError::Exists] when `path` is there, closed,
    /// unclosed or empty ([Self::reopen] takes it). The file and its directory are synced.
    pub fn create(path: &Path) -> Result<Self, FsError> {
        Self::new_file(path, false)
    }

    /// A new file at `path` for pieces back to back ([PieceStore::create_whole]), created exclusively as
    /// [Self::create]; the file and its directory are synced.
    pub fn create_whole(path: &Path) -> Result<Self, FsError> {
        Self::new_file(path, true)
    }

    /// The file at `path`, appended to in place; created (and its directory synced) if it isn't there. Its length
    /// is where the writer starts.
    pub fn append(path: &Path) -> Result<Self, FsError> {
        let (file, created) = lock::open(path, Open::Either)?;
        let sink = Self::locked(file, path, true);
        if created {
            sink.sync_new()?;
        }
        Ok(sink)
    }

    /// The file at `path`, appended to in place, closed or not ([PieceStore::open_whole]); None when it isn't
    /// there.
    pub fn open_whole(path: &Path) -> Result<Option<Self>, FsError> {
        Ok(lock::open_existing(path)?.map(|file| Self::locked(file, path, true)))
    }

    /// The file of one piece at `path` to write on, closed or not: a resume reads which from its bytes; None when it
    /// isn't there.
    pub fn reopen(path: &Path) -> Result<Option<Self>, FsError> {
        Ok(lock::open_existing(path)?.map(|file| Self::locked(file, path, false)))
    }

    /// The file at `path` to write over in place, holding pieces back to back, locked as a writer's: a seal's
    /// ([crate::writer::seal]). None when it isn't there.
    pub(crate) fn to_overwrite(path: &Path) -> Result<Option<Self>, FsError> {
        Ok(lock::open_to_overwrite(path)?.map(|file| Self::locked(file, path, true)))
    }

    /// A new file at `path`, holding pieces back to back with `pieces`, synced with its directory.
    fn new_file(path: &Path, pieces: bool) -> Result<Self, FsError> {
        let (file, _) = lock::open(path, Open::New)?;
        let sink = Self::locked(file, path, pieces);
        sink.sync_new()?;
        Ok(sink)
    }

    /// The sink of `file`, opened and locked as `path`.
    fn locked(file: Locked, path: &Path, pieces: bool) -> Self {
        let warning = lock::warning(file.file(), path);
        Self {
            file,
            path: path.to_path_buf(),
            base: 0,
            pieces,
            warning,
        }
    }

    /// Sync a file just created and its directory, so its name survives a crash.
    fn sync_new(&self) -> Result<(), FsError> {
        self.file
            .file()
            .sync_all()
            .map_err(io_err("syncing the new file", &self.path))?;
        sync_dir(&self.path).map_err(io_err("syncing the directory", &self.path))
    }
}

impl TapeSink for FileSink {
    type Error = FsError;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        let file = self.file.file_mut();
        // on Windows the file is open to write, not to append (lock::open_file), and a positional read moves its
        // pointer
        #[cfg(windows)]
        io::Seek::seek(file, io::SeekFrom::End(0))
            .map_err(io_err("writing the file", &self.path))?;
        file.write_all(bytes)
            .map_err(io_err("writing the file", &self.path))
    }

    fn sync(&mut self) -> Result<(), FsError> {
        self.file
            .file()
            .sync_data()
            .map_err(io_err("syncing the file", &self.path))
    }

    /// Nothing: the file has its name from the start, and the writer synced its bytes.
    fn close(&mut self) -> Result<(), FsError> {
        Ok(())
    }

    fn size(&self) -> Result<u64, FsError> {
        Ok(self.len()?.saturating_sub(self.base))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), FsError> {
        file_offset(self.base, offset)
            .and_then(|at| read_file_at(self.file.file(), at, buf))
            .map_err(io_err("reading the file", &self.path))
    }

    fn truncate(&mut self, len: u64) -> Result<(), FsError> {
        let truncate = |file: &mut File| {
            let len = file_offset(self.base, len)?;
            file.set_len(len)?;
            // a file opened for writing at its start writes at the new end too (one opened to append always does)
            io::Seek::seek(file, io::SeekFrom::Start(len))?;
            file.sync_all()
        };
        truncate(self.file.file_mut()).map_err(io_err("truncating the file", &self.path))
    }

    fn refuses_cut(error: &FsError) -> bool {
        matches!(error, FsError::Mapped(_))
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn holds_pieces(&self) -> bool {
        self.pieces
    }

    fn rebase(&mut self, base: u64) -> Result<(), FsError> {
        self.base = check_base(base, self.len()?, self.holds_pieces()).map_err(|refused| {
            FsError::Base {
                path: self.path.clone(),
                refused,
            }
        })?;
        Ok(())
    }
}

impl FileSink {
    /// The name of the file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Set when the file is on a network or user-space file system, where the lock may not keep a second writer
    /// out: the application shows it. Writing goes on.
    pub fn warning(&self) -> Option<&FsWarning> {
        self.warning.as_ref()
    }

    /// Write `bytes` over the file's bytes at `offset` in the piece, not past its end.
    pub(crate) fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<(), FsError> {
        let what = "writing over the file";
        let end = file_offset(self.base, offset)
            .and_then(|at| file_offset(at, crate::seal::wide(bytes.len())))
            .map_err(io_err(what, &self.path))?;
        if end > self.len()? {
            return Err(io_err(what, &self.path)(
                io::ErrorKind::UnexpectedEof.into(),
            ));
        }
        file_offset(self.base, offset)
            .and_then(|at| write_file_at(self.file.file(), at, bytes))
            .map_err(io_err(what, &self.path))
    }

    /// The whole length of the file.
    fn len(&self) -> Result<u64, FsError> {
        Ok(self
            .file
            .file()
            .metadata()
            .map_err(io_err("reading the file's length", &self.path))?
            .len())
    }
}

/// Piece files: a [PieceStore] of [FileSink]s keyed by a piece's seq, each piece a file of a directory, or every
/// key the one file that holds all pieces of a chain.
///
/// A piece file of a directory is named by its seq, and by a label after it when the caller gave one with the cut
/// ([FilePieces::set_next_label]): `00000042-2026-12-12.wwt`. The seq is what a name is read by; a name without a
/// label reads as before, and a chain may hold both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePieces {
    names: Names,
    next_label: Option<String>,
    label_bytes_max: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Names {
    /// Key `seq` is a file of `dir`: [crate::piece_name] (`seq`), or its labelled name
    Dir(PathBuf),
    /// Every key is this file
    File(PathBuf),
}

impl FilePieces {
    /// The pieces in `dir` (which must exist), key `seq` the file `dir/`[crate::piece_name] (`seq`), or the file of that
    /// seq with a label after it.
    pub fn new(dir: &Path) -> Self {
        Self::with(Names::Dir(dir.to_path_buf()))
    }

    /// The one file `path` under every key: the file of a chain whose pieces are all in one
    /// ([PieceTapes::One](ww_tape::PieceTapes::One)). Labels are not used: the file has the caller's name.
    pub fn file(path: &Path) -> Self {
        Self::with(Names::File(path.to_path_buf()))
    }

    fn with(names: Names) -> Self {
        Self {
            names,
            next_label: None,
            label_bytes_max: LABEL_BYTES_MAX_DEFAULT,
        }
    }

    /// The longest label [Self::set_next_label] takes, in bytes ([LABEL_BYTES_MAX_DEFAULT] unless set).
    pub fn label_bytes_max(&self) -> usize {
        self.label_bytes_max
    }

    /// Take labels of up to `max` bytes. A name already written with a longer one still reads
    /// ([crate::chain::LABEL_BYTES_READ_MAX]).
    #[must_use]
    pub fn with_label_bytes_max(mut self, max: usize) -> Self {
        self.label_bytes_max = max;
        self
    }

    /// Name the next piece file created after its seq with `label` (None: by its seq only), such as the day the
    /// piece holds. Call it before the cut that creates the piece
    /// ([PieceChain::store_mut](ww_tape::PieceChain::store_mut)); the piece takes it once and the next one starts
    /// without. A chain whose pieces are in one file ([FilePieces::file]) ignores it.
    ///
    /// A label that is empty, longer than [Self::label_bytes_max] or holds a path separator or another character a
    /// file name can't ([crate::chain::check_label]) is [FsError::Label], and the label set before stays.
    pub fn set_next_label(&mut self, label: Option<&str>) -> Result<(), FsError> {
        if let Some(label) = label {
            check_label(label, self.label_bytes_max)?;
        }
        self.next_label = label.map(str::to_owned);
        Ok(())
    }

    /// The label set for the next piece.
    pub fn next_label(&self) -> Option<&str> {
        self.next_label.as_deref()
    }

    /// The file of `key`: the piece file there with its seq, whatever its label; when there is none, the file a
    /// piece of `key` is created as (with the label set for the next piece).
    pub fn path_of(&self, key: u64) -> PathBuf {
        match &self.names {
            Names::Dir(dir) => match Self::existing(dir, key) {
                Ok(Some(path)) => path,
                _ => dir.join(piece_name_labelled(key, self.next_label.as_deref())),
            },
            Names::File(path) => path.clone(),
        }
    }

    /// The lowest-named file of the directory with seq `key`.
    fn existing(dir: &Path, key: u64) -> Result<Option<PathBuf>, FsError> {
        Ok(piece_files(dir)?
            .into_iter()
            .find(|f| f.seq == key)
            .map(|f| f.path))
    }

    /// Like [Self::path_of], a failure to list the directory returned.
    fn path_for(&self, key: u64) -> Result<PathBuf, FsError> {
        match &self.names {
            Names::Dir(dir) => Ok(Self::existing(dir, key)?
                .unwrap_or_else(|| dir.join(piece_name_labelled(key, self.next_label.as_deref())))),
            Names::File(path) => Ok(path.clone()),
        }
    }
}

impl PieceStore for FilePieces {
    type Key = u64;
    type Error = FsError;
    type Sink = FileSink;
    type Source = FileSource;

    fn key_of(&self, seq: u64) -> u64 {
        seq
    }

    /// A new file for `key` named with the label set for the next piece; refused ([FsError::Exists]) when a file of
    /// that seq is there, under any label.
    fn create(&mut self, key: &u64) -> Result<FileSink, FsError> {
        if let Names::Dir(dir) = &self.names
            && let Some(path) = Self::existing(dir, *key)?
        {
            return Err(FsError::Exists(path));
        }
        let sink = FileSink::create(&self.path_for(*key)?)?;
        self.next_label = None;
        Ok(sink)
    }

    fn reopen(&mut self, key: &u64) -> Result<Option<FileSink>, FsError> {
        FileSink::reopen(&self.path_for(*key)?)
    }

    /// The file of `key`, closed or not: a chain reads from its bytes whether it is closed.
    fn closed(&self, key: &u64) -> Result<Option<FileSource>, FsError> {
        match FileSource::open(&self.path_for(*key)?) {
            Ok(src) => Ok(Some(src)),
            Err(FsError::Io { error, .. }) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn create_whole(&mut self, key: &u64) -> Result<FileSink, FsError> {
        FileSink::create_whole(&self.path_for(*key)?)
    }

    fn open_whole(&mut self, key: &u64) -> Result<Option<FileSink>, FsError> {
        FileSink::open_whole(&self.path_for(*key)?)
    }

    /// The lowest piece file of the directory from `from` on, by its name ([crate::piece_name], with a label or without); names of another shape
    /// are passed over. The file of a chain in one file is piece 0.
    fn first_from(&self, from: u64) -> Result<Option<u64>, FsError> {
        let dir = match &self.names {
            Names::Dir(dir) => dir,
            Names::File(path) => return Ok((from == 0 && !none_at(path)).then_some(0)),
        };
        Ok(piece_files(dir)?
            .into_iter()
            .map(|f| f.seq)
            .find(|&seq| seq >= from))
    }

    /// Delete the piece's file and sync its directory, so the removal survives a crash.
    fn remove(&mut self, key: &u64) -> Result<bool, FsError> {
        let path = self.path_for(*key)?;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io_err("removing the piece's file", &path)(e)),
        }
        sync_dir(&path).map_err(io_err("syncing the directory", &path))?;
        Ok(true)
    }

    /// Refused ([FsError::Whole]): a file keeps every byte.
    fn drop_front(&mut self, key: &u64, _to: u64) -> Result<Option<u64>, FsError> {
        Err(FsError::Whole(self.path_for(*key)?))
    }
}

/// A file read by positional reads, a closed piece or any tape: the [ByteSource] of a file for a
/// [TapeReader](ww_tape::TapeReader).
#[derive(Debug)]
pub struct FileSource {
    file: File,
    path: PathBuf,
}

impl FileSource {
    /// The file at `path`, opened to read.
    pub fn open(path: &Path) -> Result<Self, FsError> {
        let file = File::open(path).map_err(io_err("opening the file", path))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// The path it was opened by.
    #[cfg(any(unix, windows))]
    pub(crate) fn named(&self) -> &Path {
        &self.path
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn open_file(&self) -> &File {
        &self.file
    }

    /// A second handle of the open file, sharing its offset and lock state.
    #[cfg(any(unix, windows))]
    pub(crate) fn try_clone(&self) -> Result<Self, FsError> {
        let file = self
            .file
            .try_clone()
            .map_err(io_err("opening the file again", &self.path))?;
        Ok(Self {
            file,
            path: self.path.clone(),
        })
    }

    /// The metadata of the open file (`fstat`), not of whatever its path names now: a file replaced on disk by a
    /// rename after the open keeps the metadata it had. On unix its device and inode
    /// ([MetadataExt](std::os::unix::fs::MetadataExt)) tell it apart from the file the path names now.
    pub fn metadata(&self) -> Result<std::fs::Metadata, FsError> {
        self.file
            .metadata()
            .map_err(io_err("reading the file's metadata", &self.path))
    }
}

impl ByteSource for FileSource {
    type Error = FsError;

    fn size(&self) -> Result<u64, FsError> {
        Ok(self
            .file
            .metadata()
            .map_err(io_err("reading the file's length", &self.path))?
            .len())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), FsError> {
        read_file_at(&self.file, offset, buf).map_err(io_err("reading the file", &self.path))
    }
}

/// Whether nothing is at `path`: nothing to resume. A name that can't be looked at counts as there, so opening it
/// reports why.
pub(crate) fn none_at(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Sync the directory a file is in, so a new name survives a crash. Windows has no such call (NTFS
/// journals names itself).
#[cfg_attr(
    not(unix),
    expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as on unix, where the sync can fail"
    )
)]
fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file system that takes no writes is its own refusal, whichever step met it, and says so in its text.
    #[test]
    fn a_read_only_file_system_is_its_own_refusal() {
        let path = Path::new("/media/card/x.wwt");
        let e =
            io_err("creating the file", path)(io::Error::from(io::ErrorKind::ReadOnlyFilesystem));
        assert!(matches!(&e, FsError::ReadOnly(p) if p == path), "{e:?}");
        assert_eq!(
            e.to_string(),
            "/media/card/x.wwt: on a read-only file system"
        );
        let other =
            io_err("creating the file", path)(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(matches!(other, FsError::Io { .. }), "{other:?}");
    }

    /// A child forked while a sink holds its lock, which runs no `exec`, holds no lock: the writer's process takes
    /// the file again as soon as the writer is dropped. Without the fork handler the child would share the open
    /// file, and with it the `flock`, until it exits.
    #[cfg(unix)]
    #[test]
    #[expect(
        unsafe_code,
        reason = "fork, sleep, _exit, kill and waitpid have no safe binding"
    )]
    fn a_forked_child_holds_no_lock() {
        let dir = std::env::temp_dir().join(format!("ww_tape_sink_fork_{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wwt");
        let mut sink = FileSink::create(&path).unwrap();
        sink.write_all(b"abc").unwrap();
        // SAFETY: the child calls only async-signal-safe functions (sleep, _exit) and returns never
        let child = unsafe { libc::fork() };
        assert!(child >= 0, "fork failed");
        if child == 0 {
            // SAFETY: async-signal-safe; the child ends without running the parent's destructors
            unsafe {
                libc::sleep(60);
                libc::_exit(0);
            }
        }
        drop(sink);
        let again = FileSink::reopen(&path);
        // SAFETY: `child` is this process's child, killed and reaped once
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, core::ptr::null_mut(), 0);
        }
        assert!(matches!(again, Ok(Some(_))), "{:?}", again.err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A child started by `posix_spawn`, as `std::process::Command` starts most, runs no fork handler and has the
    /// lock's descriptor until its `exec`. The drop of the writer lets the lock go all the same. Two FIFOs hold the
    /// child in between: it opens the first to say that it is there, and waits for the other end of the second.
    #[cfg(target_os = "linux")]
    #[test]
    #[expect(
        unsafe_code,
        reason = "posix_spawn with file actions, mkfifo and waitpid have no safe binding"
    )]
    fn a_child_before_its_exec_holds_no_lock_of_a_dropped_writer() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let dir = std::env::temp_dir().join(format!("ww_tape_sink_spawn_{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = |name: &str| {
            let path = dir.join(name);
            let c = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: a string that ends in NUL
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            (path, c)
        };
        let ((there, there_c), (go, go_c)) = (fifo("there"), fifo("go"));
        let path = dir.join("a.wwt");
        let sink = FileSink::create(&path).unwrap();
        // posix_spawn returns only after the child's exec
        let spawned = std::thread::spawn(move || {
            let program = c"/proc/self/exe";
            let args = [
                program.as_ptr().cast_mut(),
                c"--list".as_ptr().cast_mut(),
                core::ptr::null_mut(),
            ];
            let env = [core::ptr::null_mut()];
            let mut child = 0;
            // SAFETY: the actions are initialised before their use and destroyed once; every string ends in NUL,
            // both arrays in a null pointer, and all outlive the calls
            unsafe {
                let mut actions = core::mem::zeroed::<libc::posix_spawn_file_actions_t>();
                assert_eq!(libc::posix_spawn_file_actions_init(&raw mut actions), 0);
                for (fd, path, how) in [
                    (0, &there_c, libc::O_RDONLY),
                    (0, &go_c, libc::O_RDONLY),
                    (1, &CString::from(c"/dev/null"), libc::O_WRONLY),
                ] {
                    let added = libc::posix_spawn_file_actions_addopen(
                        &raw mut actions,
                        fd,
                        path.as_ptr(),
                        how,
                        0,
                    );
                    assert_eq!(added, 0);
                }
                let (args, env) = (args.as_ptr(), env.as_ptr());
                let r = libc::posix_spawn(
                    &raw mut child,
                    program.as_ptr(),
                    &raw const actions,
                    core::ptr::null(),
                    args,
                    env,
                );
                libc::posix_spawn_file_actions_destroy(&raw mut actions);
                assert_eq!(r, 0);
                libc::waitpid(child, core::ptr::null_mut(), 0);
            }
        });
        let to = |path: &Path| std::fs::OpenOptions::new().write(true).open(path).unwrap();
        // returns once the child opens the other end
        let there = to(&there);
        drop(sink);
        let again = FileSink::reopen(&path);
        drop((there, to(&go)));
        spawned.join().unwrap();
        assert!(matches!(again, Ok(Some(_))), "{:?}", again.err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file on a network or user-space file system (a fake NFS type here) gets a warning naming it; writing goes
    /// on. A local one gets none.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_shared_file_system_is_a_warning() {
        let dir = std::env::temp_dir().join(format!("ww_tape_sink_warn_{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wwt");
        lock::FAKE_MAGIC.with(|m| m.set(Some(0x6969)));
        let mut sink = FileSink::create(&path).unwrap();
        lock::FAKE_MAGIC.with(|m| m.set(None));
        let w = sink.warning().expect("NFS is a shared file system").clone();
        assert_eq!(w.fs(), lock::SharedFs::Nfs);
        assert_eq!(w.path(), path);
        assert!(
            w.to_string()
                .starts_with(&format!("{}: on NFS,", path.display())),
            "{w}"
        );
        sink.write_all(b"abc").unwrap();
        sink.sync().unwrap();
        drop(sink);
        lock::FAKE_MAGIC.with(|m| m.set(Some(0xEF53)));
        let sink = FileSink::reopen(&path).unwrap().unwrap();
        lock::FAKE_MAGIC.with(|m| m.set(None));
        assert_eq!(sink.warning(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A reopened file is cut to a length and appended to after it, also after a positional read: a resume's cut of
    /// a torn end. On Windows a file opened to append can't be cut.
    #[test]
    fn a_reopened_file_is_cut_and_appended_to() {
        let dir = std::env::temp_dir().join(format!("ww_tape_sink_cut_{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wwt");
        let mut sink = FileSink::create(&path).unwrap();
        sink.write_all(b"abcdef").unwrap();
        drop(sink);
        let mut sink = FileSink::reopen(&path).unwrap().unwrap();
        sink.truncate(3).unwrap();
        let mut b = [0; 2];
        sink.read_at(0, &mut b).unwrap();
        assert_eq!(&b, b"ab");
        sink.write_all(b"xy").unwrap();
        sink.read_at(1, &mut b).unwrap();
        sink.write_all(b"z").unwrap();
        drop(sink);
        assert_eq!(std::fs::read(&path).unwrap(), b"abcxyz");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each refusal's text names the file and the kind once; an io error's text names the file, what was done and
    /// the error's kind, and the system's error is its source, said once.
    #[test]
    fn an_error_text_names_the_file_and_the_kind() {
        use core::error::Error;

        let dir = std::env::temp_dir().join(format!("ww_tape_sink_texts_{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.wwt");
        let shown = path.display();

        let mut sink = FileSink::create(&path).unwrap();
        let e = FileSink::reopen(&path).err().unwrap();
        assert_eq!(e.to_string(), format!("{shown}: locked by another writer"));
        let e = FileSink::create(&path).err().unwrap();
        assert_eq!(e.to_string(), format!("{shown}: already exists"));
        assert!(e.source().is_none());

        sink.write_all(b"abc").unwrap();
        let e = sink.rebase(1).unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("{shown}: a piece can't start there: a sink of one piece takes no base but 0")
        );
        assert!(e.source().is_none());
        sink.close().unwrap();
        drop(sink);

        let e = FileSink::create(&path).err().unwrap();
        assert_eq!(e.to_string(), format!("{shown}: already exists"));

        let e = FileSink::append(&dir).err().unwrap();
        assert_eq!(
            e.to_string(),
            format!("{}: not a regular file", dir.display())
        );

        let missing = dir.join("gone").join("y.wwt");
        let e = FileSink::append(&missing).err().unwrap();
        assert_eq!(
            e.to_string(),
            format!("{}: creating the file: entity not found", missing.display())
        );
        let os = e.source().unwrap().to_string();
        assert!(!e.to_string().contains(&os), "{e} repeats {os}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
