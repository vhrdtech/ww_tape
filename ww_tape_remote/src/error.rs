//! [RemoteError]: why a read of a remote file gave nothing.

use core::fmt;
use core::ops::Range;
use std::io;

use crate::cache::CacheError;
use crate::transport::TransportError;

/// Why a read of a remote file, or opening one, gave nothing.
///
/// None of these says that the tape is damaged: an application keeps none of them as a fact about the file.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemoteError {
    /// Bytes of a [Reading::Present](crate::Reading::Present) read are not here. The range spans them, they are asked
    /// for, and a [News::Arrived](crate::News::Arrived) comes with them.
    NotHere { range: Range<u64> },
    /// Bytes of a [Reading::Wait](crate::Reading::Wait) read did not come before its deadline. The range spans them,
    /// and `link` says why the home is not reached, when it isn't.
    Late {
        range: Range<u64>,
        link: Option<TransportError>,
    },
    /// The home gives no bytes of this file: [TransportError::Gone] or [TransportError::Refused]. When a folder is
    /// opened, a home that refuses to list its files; for a file, also a home that has not listed them yet.
    Transport(TransportError),
    /// The read ends at `end`, past the file's length `len`.
    PastEnd { end: u64, len: u64 },
    /// The home lists no file of this name.
    NotListed(String),
    /// The cache has no place for the file.
    Cache(CacheError),
    /// The threads that fetch could not be started.
    Threads(io::Error),
}

impl RemoteError {
    /// Whether the bytes may still come: the same read may work later.
    pub fn may_come(&self) -> bool {
        matches!(self, Self::NotHere { .. } | Self::Late { .. })
    }

    /// The kind of the [io::Error] it becomes.
    pub(crate) fn kind(&self) -> io::ErrorKind {
        match self {
            Self::NotHere { .. } => io::ErrorKind::WouldBlock,
            Self::Late { .. } => io::ErrorKind::TimedOut,
            Self::Transport(TransportError::Gone) | Self::NotListed(_) => io::ErrorKind::NotFound,
            Self::Transport(TransportError::Refused(_)) => io::ErrorKind::PermissionDenied,
            Self::Transport(_) => io::ErrorKind::NotConnected,
            Self::PastEnd { .. } => io::ErrorKind::UnexpectedEof,
            // not the cause's own kind: a file the cache lacks is not one the home lacks
            Self::Cache(_) | Self::Threads(_) => io::ErrorKind::Other,
        }
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHere { range } => {
                write!(f, "bytes {}..{} are not here yet", range.start, range.end)
            }
            Self::Late { range, .. } => write!(
                f,
                "bytes {}..{} did not come in time",
                range.start, range.end
            ),
            Self::Transport(_) => write!(f, "the other machine gave nothing"),
            Self::PastEnd { end, len } => {
                write!(
                    f,
                    "a read up to byte {end} of a file that ends at byte {len}"
                )
            }
            Self::NotListed(name) => write!(f, "the other machine lists no file {name:?}"),
            Self::Cache(_) => write!(f, "the block cache failed"),
            Self::Threads(_) => write!(f, "the threads that fetch could not be started"),
        }
    }
}

impl core::error::Error for RemoteError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Transport(e) | Self::Late { link: Some(e), .. } => Some(e),
            Self::Cache(e) => Some(e),
            Self::Threads(e) => Some(e),
            Self::NotHere { .. }
            | Self::Late { link: None, .. }
            | Self::PastEnd { .. }
            | Self::NotListed(_) => None,
        }
    }
}

impl From<CacheError> for RemoteError {
    fn from(error: CacheError) -> Self {
        Self::Cache(error)
    }
}

impl From<TransportError> for RemoteError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}
