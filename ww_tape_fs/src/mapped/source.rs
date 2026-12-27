//! What a [MappedTape](super::MappedTape) maps ([MapSource]), and a file of this machine as one ([FileSource]).

use core::any::Any;
use core::ops::Range;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use ww_tape::ByteSource;

use super::sys::FileId;
use crate::sink::{FileSource, FsError, io_err};

/// A [ByteSource] whose bytes lie in a file of this machine, each at its own offset: what a tape maps.
///
/// The file may lack bytes, such as a cache that fills as it is read. A mapped read therefore asks for a range with
/// [Self::bring] before it touches the pages, and never takes a page it was not given for the tape's bytes.
///
/// Bytes below [ByteSource::size] never change, and nothing cuts the file below them while it is mapped (the
/// [module docs](super) say what a program that does so causes).
pub trait MapSource: ByteSource + Sized {
    /// What tells the file mapped from one that took its place.
    type Identity;

    /// The tape's name in errors.
    fn path(&self) -> &Path;

    /// The file to map.
    fn file(&self) -> &File;

    /// What the file is.
    fn identity(&self) -> Result<Self::Identity, Self::Error>;

    /// Another handle of the same bytes, for a reader that looks at them again.
    fn again(&self) -> Result<Self, Self::Error>;

    /// The tape as it is now: a refresh reads it again when this differs.
    fn look(&self) -> Result<Look, Self::Error>;

    /// Whether another file took the place of the one that is `mapped`.
    fn is_replaced(&self, mapped: &Self::Identity) -> Result<bool, Self::Error>;

    /// Make sure that the bytes `range` of the tape can be read, by waiting for them or with an error that says they
    /// are not here yet. True when they lie in the file, false when only [ByteSource::read_at] gives them.
    fn bring(&self, range: Range<u64>) -> Result<bool, Self::Error>;

    /// Make the file at least `len` long, the bytes a mapping covers: a page past the end of a file can't be touched.
    fn reserve(&self, len: u64) -> Result<(), Self::Error>;

    /// What is to live as long as a mapping of the file; None when the mapping needs nothing.
    fn keep(&self) -> Option<Arc<dyn Any + Send + Sync>>;
}

/// The length and time of change of a tape's file, as [MapSource::look] finds them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// [ByteSource::size]
    pub len: u64,
    /// None where a change always shows in the length.
    pub modified: Option<SystemTime>,
}

impl MapSource for FileSource {
    /// Its device and inode, or the volume and file id on Windows.
    type Identity = FileId;

    fn path(&self) -> &Path {
        self.named()
    }

    fn file(&self) -> &File {
        self.open_file()
    }

    fn identity(&self) -> Result<FileId, FsError> {
        FileId::of_file(self.open_file(), &self.metadata()?)
            .map_err(io_err("reading the file's identity", self.named()))
    }

    fn again(&self) -> Result<Self, FsError> {
        self.try_clone()
    }

    fn look(&self) -> Result<Look, FsError> {
        let meta = self.metadata()?;
        Ok(Look {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn is_replaced(&self, mapped: &FileId) -> Result<bool, FsError> {
        let named = FileId::of_path(self.named())
            .map_err(io_err("looking at the file's name", self.named()))?;
        Ok(named != *mapped)
    }

    /// The whole file is here.
    #[inline]
    fn bring(&self, _range: Range<u64>) -> Result<bool, FsError> {
        Ok(true)
    }

    fn reserve(&self, _len: u64) -> Result<(), FsError> {
        Ok(())
    }

    fn keep(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}
