//! What a follower reads a chain through ([ChainFiles]), and the file system as one ([LocalChain]).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ww_tape::PieceTapes;

use super::wake::FollowWake;
use crate::chain::list;
use crate::positional::read_some_at;

/// The files of a chain as a [ChainFollower](super::ChainFollower) sees them: which pieces are there, their bytes,
/// and a wait for a change.
///
/// [LocalChain] is the file system. Another crate brings files from elsewhere, such as another machine.
///
/// A byte once read never changes in a file that is not replaced ([FollowedFile::is_replaced]). The torn end that a
/// crash left may be cut back and written again.
pub trait ChainFiles {
    /// An open piece file.
    type File: FollowedFile;
    /// A wait for a change of the files.
    type Wake: ChainWake;

    /// Whether each piece has a file of its own, or every piece is in one.
    fn tapes(&self) -> PieceTapes;

    /// The sequence numbers of the piece files there, ascending, each once. With [PieceTapes::One] it is 0 when the
    /// file is there.
    fn pieces(&self) -> io::Result<Vec<u64>>;

    /// The file of piece `piece` as it is now; an [io::ErrorKind::NotFound] when it is not there.
    fn open(&mut self, piece: u64) -> io::Result<Self::File>;

    /// A wait of its own for a change: one made after this returns is never missed.
    fn wake(&self) -> Self::Wake;
}

/// An open piece file of a [ChainFiles].
pub trait FollowedFile {
    /// Read some bytes from `offset` into `buf` and say how many: 0 at the end of what is there now.
    ///
    /// An [io::ErrorKind::WouldBlock] says that the bytes are on their way and a [ChainWake] will tell of them. An
    /// [io::ErrorKind::NotFound] says that the file was removed and the bytes are gone.
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Whether other bytes took the file's place since it was opened.
    ///
    /// The follower then opens the piece again, and goes on only where the last block it read lies unchanged.
    fn is_replaced(&self) -> bool {
        false
    }
}

/// A wait for a change of a chain's files, as [FollowWake] describes it.
pub trait ChainWake: Send + Sync {
    /// Whether a change ends a wait before its `at_most` is up.
    fn watches(&self) -> bool;

    /// Return once a file changed since this was made or since the last wait returned, or `at_most` passed.
    fn wait(&self, at_most: Duration);

    /// The same wait for a thread that waits for a task; None when only time ends it.
    fn for_task(&self) -> io::Result<Option<TaskWake>>;
}

/// A [ChainWake] whose wait another thread can end.
pub struct TaskWake {
    /// [ChainWake::wait].
    pub wait: Box<dyn FnMut(Duration) + Send>,
    /// Dropped, it ends the wait under way at once, and any later one.
    pub end: Box<dyn Send + Sync>,
}

impl core::fmt::Debug for TaskWake {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TaskWake").finish_non_exhaustive()
    }
}

/// A chain in a directory of this machine's file system, or in one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalChain {
    path: PathBuf,
    tapes: PieceTapes,
}

impl LocalChain {
    /// The chain at `path`: its directory, or with [PieceTapes::One] its file. Nothing needs to be there yet.
    pub fn new(path: &Path, tapes: PieceTapes) -> Self {
        Self {
            path: path.to_path_buf(),
            tapes,
        }
    }
}

impl ChainFiles for LocalChain {
    type File = File;
    type Wake = FollowWake;

    fn tapes(&self) -> PieceTapes {
        self.tapes
    }

    fn pieces(&self) -> io::Result<Vec<u64>> {
        if self.tapes == PieceTapes::One {
            return Ok(if self.path.exists() { vec![0] } else { vec![] });
        }
        let mut seqs: Vec<u64> = list(&self.path)?.into_iter().map(|f| f.seq).collect();
        seqs.dedup();
        Ok(seqs)
    }

    /// The piece file with that seq, whatever its label.
    fn open(&mut self, piece: u64) -> io::Result<File> {
        match self.tapes {
            PieceTapes::Each => File::open(
                list(&self.path)?
                    .into_iter()
                    .find(|f| f.seq == piece)
                    .map_or_else(|| self.path.join(crate::piece_name(piece)), |f| f.path),
            ),
            PieceTapes::One => File::open(&self.path),
        }
    }

    fn wake(&self) -> FollowWake {
        FollowWake::new(watched(&self.path, self.tapes))
    }
}

impl FollowedFile for File {
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_some_at(self, offset, buf)
    }
}

/// `file` read from `at` on, as a walk of its blocks reads it.
pub(super) struct ReadFrom<'a, F> {
    file: &'a F,
    at: u64,
}

impl<'a, F: FollowedFile> ReadFrom<'a, F> {
    pub(super) fn new(file: &'a F, at: u64) -> Self {
        Self { file, at }
    }
}

impl<F: FollowedFile> io::Read for ReadFrom<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_some(self.at, buf)?;
        self.at = self.at.saturating_add(super::wide(n));
        Ok(n)
    }
}

/// The directory whose changes wake a follower of the chain at `path`: the chain's directory, or the directory of
/// its one file.
fn watched(path: &Path, tapes: PieceTapes) -> &Path {
    match tapes {
        PieceTapes::Each => path,
        // a bare file name has the empty path as its parent, which can't be watched
        PieceTapes::One => path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_one_file_named_bare_watches_the_current_directory() {
        assert_eq!(
            watched(Path::new("chain.wwt"), PieceTapes::One),
            Path::new(".")
        );
        assert_eq!(
            watched(Path::new("/data/chain.wwt"), PieceTapes::One),
            Path::new("/data")
        );
        assert_eq!(
            watched(Path::new("chains/a"), PieceTapes::Each),
            Path::new("chains/a")
        );
    }
}
