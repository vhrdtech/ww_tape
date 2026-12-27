//! Reads and writes of an open file at an offset, which move no file position.
//!
//! On a system with neither unix's nor Windows' positional calls they seek and seek back, so two threads there must not
//! share a handle.

use std::fs::File;
use std::io;
#[cfg(not(any(unix, windows)))]
use std::io::{Read, Seek, Write};

/// Fill `buf` from `offset` of `file`; an [io::ErrorKind::UnexpectedEof] where the file ends before.
#[cfg(unix)]
pub fn read_file_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

/// Read some bytes from `offset` of `file` into `buf` and say how many: 0 at its end.
#[cfg(unix)]
pub(crate) fn read_some_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

/// Read some bytes from `offset` of `file` into `buf` and say how many: 0 at its end.
#[cfg(windows)]
pub(crate) fn read_some_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

/// Read some bytes from `offset` of `file` into `buf` and say how many: 0 at its end.
#[cfg(not(any(unix, windows)))]
pub(crate) fn read_some_at(mut file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let back = file.stream_position()?;
    file.seek(io::SeekFrom::Start(offset))?;
    let r = file.read(buf);
    file.seek(io::SeekFrom::Start(back))?;
    r
}

/// Write all of `bytes` at `offset` of `file`, which grows where they reach past its end.
#[cfg(unix)]
pub fn write_file_at(file: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

/// Write all of `bytes` at `offset` of `file`, which grows where they reach past its end.
#[cfg(windows)]
pub fn write_file_at(file: &File, mut offset: u64, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(file, bytes, offset)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                let past_end = || io::Error::from(io::ErrorKind::InvalidData);
                bytes = bytes.get(n..).ok_or_else(past_end)?;
                let n =
                    u64::try_from(n).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                offset = offset.checked_add(n).ok_or_else(past_end)?;
            }
        }
    }
    Ok(())
}

/// Write all of `bytes` at `offset` of `file`, which grows where they reach past its end.
#[cfg(not(any(unix, windows)))]
pub fn write_file_at(mut file: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
    let back = file.stream_position()?;
    file.seek(io::SeekFrom::Start(offset))?;
    let w = file.write_all(bytes);
    file.seek(io::SeekFrom::Start(back))?;
    w
}

/// Fill `buf` from `offset` of `file`; an [io::ErrorKind::UnexpectedEof] where the file ends before.
#[cfg(windows)]
pub fn read_file_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, buf, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                let past_end = || io::Error::from(io::ErrorKind::InvalidData);
                buf = core::mem::take(&mut buf)
                    .get_mut(n..)
                    .ok_or_else(past_end)?;
                let n =
                    u64::try_from(n).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                offset = offset.checked_add(n).ok_or_else(past_end)?;
            }
        }
    }
    Ok(())
}

/// Fill `buf` from `offset` of `file`; an [io::ErrorKind::UnexpectedEof] where the file ends before.
#[cfg(not(any(unix, windows)))]
pub fn read_file_at(mut file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    let back = file.stream_position()?;
    file.seek(io::SeekFrom::Start(offset))?;
    let r = file.read_exact(buf);
    file.seek(io::SeekFrom::Start(back))?;
    r
}
