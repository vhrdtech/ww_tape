//! A [RemoteFile] mapped into memory: the cache's file of it, whose holes are filled as they are read.

use core::any::Any;
use core::ops::Range;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use ww_tape::ByteSource;
use ww_tape_fs::mapped::{Look, MapSource};

use crate::error::RemoteError;
use crate::file::RemoteFile;
use crate::folder::Standing;

/// [MappedTape::over](ww_tape_fs::mapped::MappedTape::over) a remote file maps its blocks in the cache. A range not
/// here is fetched and waited for with [Reading::Wait](crate::Reading::Wait), and a [RemoteError::NotHere] with
/// [Reading::Present](crate::Reading::Present).
///
/// Of a file another process keeps the blocks of, each range is checked against the hashes at each read, since that
/// process may write to it.
impl MapSource for RemoteFile {
    /// A generation never becomes another: the file's own standing says when its name was given to one.
    type Identity = ();

    /// The name the home lists it by.
    fn path(&self) -> &Path {
        Path::new(self.name())
    }

    fn file(&self) -> &File {
        self.open_file().blocks()
    }

    fn identity(&self) -> Result<(), RemoteError> {
        Ok(())
    }

    fn again(&self) -> Result<Self, RemoteError> {
        Ok(self.clone())
    }

    fn look(&self) -> Result<Look, RemoteError> {
        Ok(Look {
            len: self.size()?,
            modified: None,
        })
    }

    fn is_replaced(&self, (): &()) -> Result<bool, RemoteError> {
        Ok(self.status().standing == Standing::Replaced)
    }

    fn bring(&self, range: Range<u64>) -> Result<bool, RemoteError> {
        self.bring_to_disk(range)
    }

    fn reserve(&self, len: u64) -> Result<(), RemoteError> {
        self.shared().reserve(self.open_file(), len)
    }

    /// The file stays open in the cache, so that no eviction takes it.
    fn keep(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(self.open_file().clone())
    }
}
