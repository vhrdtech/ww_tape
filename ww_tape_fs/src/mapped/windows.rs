//! The mapping and the file's identity on Windows: a section of the file (`CreateFileMappingW`) and a view of it
//! (`MapViewOfFile`), and the file's volume serial number and 128-bit file id (`FILE_ID_INFO`).
//!
//! A read-only section can't reach past the file's end, so a mapping covers the sealed bytes exactly and a file that
//! grew needs a new mapping. While a section exists, Windows refuses to make the file shorter
//! (`ERROR_USER_MAPPED_FILE`).

use core::ptr::NonNull;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandleEx,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};

/// What a file is, whatever names it: the serial number of its volume and its file id there.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct FileId {
    volume: u64,
    file: [u8; 16],
}

impl FileId {
    /// The file `file` is open on.
    pub(super) fn of_file(file: &File, _meta: &Metadata) -> io::Result<Self> {
        let mut info = FILE_ID_INFO::default();
        let size = u32::try_from(size_of::<FILE_ID_INFO>()).map_err(io::Error::other)?;
        #[expect(
            unsafe_code,
            reason = "GetFileInformationByHandleEx has no safe binding"
        )]
        // SAFETY: the handle is open for as long as `file` lives; the buffer is a FILE_ID_INFO of `size` bytes, the
        // class FileIdInfo fills.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                core::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            volume: info.VolumeSerialNumber,
            file: info.FileId.Identifier,
        })
    }

    /// The file `path` names now, opened only to read its attributes: no share mode of another open refuses that.
    pub(super) fn of_path(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let meta = file.metadata()?;
        Self::of_file(&file, &meta)
    }
}

/// The bytes a mapping of `need` sealed bytes covers: exactly them (the [module docs](self)).
pub(super) fn room(need: usize) -> usize {
    need
}

/// The first `cap` bytes of `file` mapped read only; `cap` is at most the file's length.
pub(super) fn map(file: &File, cap: usize) -> io::Result<NonNull<u8>> {
    let size = u64::try_from(cap).map_err(io::Error::other)?.to_le_bytes();
    let [l0, l1, l2, l3, h0, h1, h2, h3] = size;
    #[expect(unsafe_code, reason = "CreateFileMappingW has no safe binding")]
    // SAFETY: a new read-only section of a file this process holds open, of `cap` bytes, no more than the file
    // holds; no security attributes and no name.
    let section = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            core::ptr::null(),
            PAGE_READONLY,
            u32::from_le_bytes([h0, h1, h2, h3]),
            u32::from_le_bytes([l0, l1, l2, l3]),
            core::ptr::null(),
        )
    };
    if section.is_null() {
        return Err(io::Error::last_os_error());
    }
    #[expect(unsafe_code, reason = "an owned handle of the new section")]
    // SAFETY: the handle CreateFileMappingW just gave, owned by nothing else and closed once, by the drop
    let section = unsafe { OwnedHandle::from_raw_handle(section) };
    #[expect(unsafe_code, reason = "MapViewOfFile has no safe binding")]
    // SAFETY: a view of the whole section, read only, at an address the system picks; the view keeps the section
    // alive once its handle is closed below, and is unmapped in Drop.
    let view = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_READ, 0, 0, cap) };
    NonNull::new(view.Value.cast::<u8>()).ok_or_else(io::Error::last_os_error)
}

/// Unmap the view at `ptr` that [map] mapped.
pub(super) fn unmap(ptr: NonNull<u8>, _cap: usize) {
    #[expect(
        unsafe_code,
        reason = "UnmapViewOfFile of the view made in Mapping::new"
    )]
    // SAFETY: the view made in Mapping::new, unmapped once: no slice of it outlives it (every MappedBytes holds the
    // Arc it lives in).
    let r = unsafe {
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
            Value: ptr.as_ptr().cast(),
        })
    };
    // an unmap of a valid view fails only on an invalid argument: nothing to do about it in a drop
    _ = r;
}
