//! [RemoteChain]: a chain of another machine, followed as one of this machine is.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;
use std::io;
use std::sync::Arc;

use ww_tape::PieceTapes;
use ww_tape_fs::chain::parse_piece_name;
use ww_tape_fs::follow::{ChainFiles, ChainWake, FollowedFile, TaskWake};

use crate::error::RemoteError;
use crate::file::{Reading, RemoteFile};
use crate::folder::{RemoteFolder, Shared, Standing, Threads};

/// A chain of a [RemoteFolder]: what a [ChainFollower](ww_tape_fs::follow::ChainFollower) follows with
/// [over](ww_tape_fs::follow::ChainFollower::over).
///
/// With [Reading::Present] the follower never waits for the transport while it reads: bytes on their way are an
/// [io::ErrorKind::WouldBlock], which its waits wait out, and the blocks before them are handed out at once. With
/// [Reading::Wait] each read waits for its bytes, and since a look reads about 1 MiB ahead, the first block comes once
/// so much of the file is here, or all of a shorter one. A task follows with the first, since a read that waits holds its thread.
///
/// A [RemoteError] reaches the caller inside the [io::Error] of a
/// [FollowError](ww_tape_fs::follow::FollowError).
#[derive(Clone)]
pub struct RemoteChain {
    folder: RemoteFolder,
    name: String,
    tapes: PieceTapes,
    reading: Reading,
}

impl RemoteChain {
    /// The chain `name` of `folder`: with [PieceTapes::Each] the files `name/PIECE`, and those without a `/` where
    /// `name` is empty; with [PieceTapes::One] the file of that name. Nothing needs to be there yet.
    ///
    /// # Panics
    ///
    /// When `reading` holds a [View](crate::View) of another folder.
    pub fn new(folder: &RemoteFolder, name: &str, tapes: PieceTapes, reading: Reading) -> Self {
        reading.check_folder(folder.shared());
        Self {
            folder: folder.clone(),
            name: name.to_owned(),
            tapes,
            reading,
        }
    }

    /// The piece number of the file `name`, when it is one of the chain.
    fn piece_of(&self, name: &str) -> Option<u64> {
        if self.tapes == PieceTapes::One {
            return (name == self.name).then_some(0);
        }
        let file = if self.name.is_empty() {
            name
        } else {
            name.strip_prefix(&self.name)?.strip_prefix('/')?
        };
        parse_piece_name(file).map(|(piece, _)| piece)
    }
}

impl ChainFiles for RemoteChain {
    type File = RemoteFile;
    type Wake = RemoteWake;

    fn tapes(&self) -> PieceTapes {
        self.tapes
    }

    fn pieces(&self) -> io::Result<Vec<u64>> {
        let listing = self.folder.listing();
        let names = listing.files.iter().map(|f| f.name.as_str());
        let mut pieces: Vec<u64> = names.filter_map(|name| self.piece_of(name)).collect();
        pieces.sort_unstable();
        pieces.dedup();
        Ok(pieces)
    }

    fn open(&mut self, piece: u64) -> io::Result<RemoteFile> {
        let listing = self.folder.listing();
        let mut names = listing.files.iter().map(|f| f.name.as_str());
        let name = names
            .find(|name| self.piece_of(name) == Some(piece))
            .ok_or(io::ErrorKind::NotFound)?;
        Ok(self.folder.file(name, self.reading.clone())?)
    }

    fn wake(&self) -> RemoteWake {
        let shared = self.folder.shared().clone();
        let seen = shared.arrivals();
        RemoteWake {
            wait: Wait {
                shared,
                seen: Arc::new(AtomicU64::new(seen)),
                _threads: self.folder.threads().clone(),
            },
        }
    }
}

impl FollowedFile for RemoteFile {
    /// At most to the end of one block. The blocks after it are asked for with it, so a follower that catches up
    /// finds most of them here.
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.read_ahead(offset, buf)?)
    }

    fn is_replaced(&self) -> bool {
        self.status().standing == Standing::Replaced
    }
}

/// A wait for something new of a [RemoteFolder]: bytes that came, a length that grew, a listing.
///
/// It ends for a change of any file of the folder, not only of the chain's.
pub struct RemoteWake {
    wait: Wait,
}

#[derive(Clone)]
struct Wait {
    shared: Arc<Shared>,
    /// What had come when it was made or the last wait returned.
    seen: Arc<AtomicU64>,
    _threads: Arc<Threads>,
}

impl Wait {
    fn wait(&self, at_most: Duration, ended: &AtomicBool) {
        let seen = self.seen.load(Ordering::Relaxed);
        let now = self.shared.wait_arrival_or(seen, at_most, ended);
        self.seen.store(now, Ordering::Relaxed);
    }
}

impl ChainWake for RemoteWake {
    fn watches(&self) -> bool {
        true
    }

    fn wait(&self, at_most: Duration) {
        self.wait.wait(at_most, &AtomicBool::new(false));
    }

    fn for_task(&self) -> io::Result<Option<TaskWake>> {
        let wait = self.wait.clone();
        let ended = Arc::new(AtomicBool::new(false));
        let end = End {
            shared: wait.shared.clone(),
            ended: ended.clone(),
        };
        Ok(Some(TaskWake {
            wait: Box::new(move |at_most| wait.wait(at_most, &ended)),
            end: Box::new(end),
        }))
    }
}

/// Dropped, it ends a [Wait] of another thread.
struct End {
    shared: Arc<Shared>,
    ended: Arc<AtomicBool>,
}

impl Drop for End {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Relaxed);
        // takes the lock the wait looks under, then wakes it: it can't miss the end between its look and its sleep
        self.shared.with(|_| ());
    }
}

impl From<RemoteError> for io::Error {
    /// The kind says what a follower makes of it: [io::ErrorKind::WouldBlock] for bytes on their way,
    /// [io::ErrorKind::TimedOut] for bytes that are late, [io::ErrorKind::NotFound] for a file the home no longer has.
    fn from(error: RemoteError) -> Self {
        Self::new(error.kind(), error)
    }
}
