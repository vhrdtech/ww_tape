//! The mapping and the file's identity on Unix: `mmap(2)` and the file's device and inode.

use core::ptr::NonNull;
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::MAP_ROOM_MIN;

/// What a file is, whatever names it: its device and inode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    /// The file `file` is open on, whose metadata is `meta`.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as on Windows, where the identity is a call of its own"
    )]
    pub(super) fn of_file(_file: &File, meta: &Metadata) -> io::Result<Self> {
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// The file `path` names now.
    pub(super) fn of_path(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}

/// The bytes a mapping of `need` sealed bytes covers: room for twice them, or [MAP_ROOM_MIN] more. Pages past the
/// file's end are mapped but never read, so a growing file needs a new mapping rarely.
pub(super) fn room(need: usize) -> usize {
    need.saturating_mul(2)
        .max(need.saturating_add(MAP_ROOM_MIN))
}

/// `cap` bytes of `file` mapped read only from its start; `cap` may reach past the file's end.
pub(super) fn map(file: &File, cap: usize) -> io::Result<NonNull<u8>> {
    use rustix::mm::{MapFlags, ProtFlags, mmap};
    #[expect(
        unsafe_code,
        reason = "mmap: the mapping a mapped read hands out slices of"
    )]
    // SAFETY: a new mapping at an address the kernel picks, of a file this process holds open; it is read only
    // and unmapped in Drop. Only pages of sealed bytes are ever read (MappedTape keeps every range below its
    // sealed length), which lie within the file.
    let p = unsafe {
        mmap(
            core::ptr::null_mut(),
            cap,
            ProtFlags::READ,
            MapFlags::SHARED,
            file,
            0,
        )
    }?;
    NonNull::new(p.cast::<u8>()).ok_or_else(|| io::Error::other("null mapping"))
}

/// Unmap the `cap` bytes at `ptr` that [map] mapped.
pub(super) fn unmap(ptr: NonNull<u8>, cap: usize) {
    // SAFETY: the mapping made in Mapping::new, of `cap` bytes, unmapped once: no slice of it outlives it (every
    // MappedBytes holds the Arc it lives in).
    #[expect(unsafe_code, reason = "munmap of the mapping made in Mapping::new")]
    let r = unsafe { rustix::mm::munmap(ptr.as_ptr().cast(), cap) };
    // an unmap of a valid mapping fails only on an invalid argument: nothing to do about it in a drop
    _ = r;
}
