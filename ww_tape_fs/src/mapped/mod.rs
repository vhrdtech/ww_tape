//! [MappedTape]: a tape file mapped into memory, its chunks read in place and an item's payload handed out as a slice
//! of the mapping ([MappedBytes]), with a hold that keeps the mapping alive (READ-7).
//!
//! A decoder takes a packet as it lies in the page cache: nothing is copied between the file and the slice. The hold
//! ([MappedBytes::hold]) goes with the slice into code that frees it later, such as a buffer a decoder keeps past the
//! call, and the mapping stays until the last hold is gone.
//!
//! **Checks.** The file's pieces, index and chunk heads are found by a [TapeReader] over positional reads, as for any
//! file. A chunk's payload is checked through the mapping in segments ([Chunk::segment_len], 64 KiB as writers make
//! them), each segment once per tape: the answer is kept and every later read of it costs nothing. An item read
//! checks the segments its payload lies in, so a seek into a large chunk checks one segment, not the chunk. The other
//! columns of a chunk (times, lengths, flags, samples, an lz4 payloads column) are checked when the chunk is opened
//! ([MappedTape::chunk]). A segment that fails is refused by name ([MapError::Segment]: the file, the chunk's offset
//! and the segment's number), and a later read of it is refused again without another check. A chunk whose writer
//! computed no payload CRCs ([Chunk::is_unchecked]) is taken as it is.
//!
//! **Sealed bytes.** Only bytes no writer of the format takes back are read through the mapping: those of a closed
//! piece, or of an unclosed one up to the end of the last block its index or scan lists ([MappedTape::sealed]). A
//! resume after a crash cuts, or leaves as a gap, only the torn end after them, so a page handed out is never cut from
//! under the mapping. Bytes past them (a block being written) are read, if at all, by positional reads.
//!
//! **Growth.** A file being written grows: [MappedTape::refresh] looks at it again and sees the chunks appended since.
//! On Unix the mapping reserves room past the file's end, so it grows without a new mapping until the file outgrows
//! that room. On Windows a mapping covers the sealed bytes exactly, so each refresh that finds more of them maps
//! again. A new mapping serves the chunks opened after it, and the holds of the old one keep it as long as they live.
//! A refresh reads the pieces again from their tails, and the unclosed one from its newest checkpoint.
//!
//! **Rewrites are refused.** A mapped file must only be appended to, as the format's writers do. A refresh refuses a
//! file whose name now leads to another file ([MapError::Replaced]), one shorter than before ([MapError::Shrunk]),
//! and one whose pieces read before changed: a piece gone, its head changed, its sealed bytes fewer
//! ([MapError::Rewritten]). A seal ([crate::writer::seal]) is such a change: it writes a closed piece's blocks over
//! themselves, payloads as they were, and its head last. After a refusal the tape opens no more chunks; what was
//! handed out stays readable. A new [MappedTape::open] maps the sealed file, while the old mapping lives on in its
//! holds.
//!
//! What the refresh cannot see is a change by something other than the format's writers between two looks: such a
//! program could cut the file under the mapping, which ends this process with `SIGBUS` on Unix, as for any mapped
//! file.
//!
//! **Systems.** On Unix the mapping is `mmap(2)`, and a file is known by its device and inode. On Windows it is a
//! read-only section of the sealed bytes and a view of it (`CreateFileMappingW`, `MapViewOfFile`), and a file is known
//! by its volume's serial number and its 128-bit file id.
//!
//! Windows refuses to make a file shorter while any section of it exists, in any process (`ERROR_USER_MAPPED_FILE`),
//! however far past the mapped bytes the cut lies. Appends and a seal work under a mapping on both systems: a seal
//! writes every block in place, at the same length, into the same file. A resume there writes on past a torn end where
//! the piece's layout has gaps ([ww_tape::Resumed::padded_to]). Else it is refused with [FsError::Mapped] until every
//! tape mapping the file and every hold of it is gone. A cut by another program fails the same way, where Unix would
//! end the reader with `SIGBUS`.

use core::any::Any;
use core::fmt;
use core::ops::Range;
use core::ptr::NonNull;
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::SystemTime;

use ww_tape::chunk::Column;
use ww_tape::index::IndexEntry;
use ww_tape::payloads::{Payloads, PayloadsError, coder};
use ww_tape::{
    Block, BlockError, BlockKind, Chunk, ChunkHead, ColumnKind, HEADER_LEN, ItemNum, ReadError,
    TapeReader,
};
use ww_tape_codecs::crc32c::Crc32c;

use crate::sink::{FileSource, FsError};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

use sys::FileId;

/// Bytes a mapping reserves past the sealed bytes at least, on Unix.
///
/// A growing file needs a new mapping rarely: the room doubles with the file beyond this. A mapping on Windows covers
/// the sealed bytes exactly.
pub const MAP_ROOM_MIN: usize = 64 << 20;

/// Why a mapped tape can't be read on.
#[derive(Debug)]
#[non_exhaustive]
pub enum MapError {
    /// Opening the file or looking at it failed.
    Fs(FsError),
    /// Mapping the file failed.
    Map { path: Arc<Path>, error: io::Error },
    /// The reader can't find the pieces, the index or a chunk's head.
    Read {
        path: Arc<Path>,
        error: ReadError<FsError>,
    },
    /// The block at `offset` isn't a good chunk block: its header or head doesn't read, or it is no chunk.
    Block {
        path: Arc<Path>,
        offset: u64,
        error: BlockError,
    },
    /// The block at `offset` reaches past the sealed bytes ([MappedTape::sealed]): it isn't known whole yet.
    Unsealed { path: Arc<Path>, offset: u64 },
    /// Segment `segment` of the payload of the chunk at `offset` doesn't match its CRC.
    Segment {
        path: Arc<Path>,
        offset: u64,
        segment: usize,
    },
    /// The payload columns of the events chunk at `offset` don't read.
    Payloads {
        path: Arc<Path>,
        offset: u64,
        error: PayloadsError,
    },
    /// The chunk at `offset` has no item `index`: it has `count`.
    NoItem {
        offset: u64,
        index: usize,
        count: usize,
    },
    /// The path now names another file than the one mapped: it was replaced.
    Replaced { path: Arc<Path> },
    /// The file is shorter than before: it was cut.
    Shrunk { path: Arc<Path>, was: u64, now: u64 },
    /// The bytes of the piece starting at `piece` changed since they were read: the file is being rewritten.
    Rewritten { path: Arc<Path>, piece: u64 },
    /// An earlier refresh refused the file; nothing more is read of it.
    Refused { path: Arc<Path> },
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fs(e) => write!(f, "{e}"),
            Self::Map { path, error } => {
                write!(f, "{}: mapping the file: {}", path.display(), error.kind())
            }
            Self::Read { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Block {
                path,
                offset,
                error,
            } => write!(
                f,
                "{}: no good chunk block at byte {offset}: {error}",
                path.display()
            ),
            Self::Unsealed { path, offset } => write!(
                f,
                "{}: the block at byte {offset} reaches past the sealed bytes",
                path.display()
            ),
            Self::Segment {
                path,
                offset,
                segment,
            } => write!(
                f,
                "{}: segment {segment} of the chunk at byte {offset} doesn't match its CRC",
                path.display()
            ),
            Self::Payloads {
                path,
                offset,
                error,
            } => write!(
                f,
                "{}: the payloads of the chunk at byte {offset} don't read: {error}",
                path.display()
            ),
            Self::NoItem {
                offset,
                index,
                count,
            } => write!(
                f,
                "the chunk at byte {offset} has {count} items, no item {index}"
            ),
            Self::Replaced { path } => {
                write!(f, "{}: replaced by another file", path.display())
            }
            Self::Shrunk { path, was, now } => write!(
                f,
                "{}: cut from {was} to {now} bytes while mapped",
                path.display()
            ),
            Self::Rewritten { path, piece } => write!(
                f,
                "{}: the piece at byte {piece} was rewritten while mapped",
                path.display()
            ),
            Self::Refused { path } => {
                write!(f, "{}: refused by an earlier refresh", path.display())
            }
        }
    }
}

impl core::error::Error for MapError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Fs(e) => Some(e),
            Self::Map { error, .. } => Some(error),
            Self::Read { error, .. } => Some(error),
            Self::Block { error, .. } => Some(error),
            Self::Payloads { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// What a [MappedTape] checked so far, over every chunk it opened.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MapStats {
    /// Segments whose CRC was computed: each at most once per tape, whatever its mappings.
    pub segments_checked: u64,
    /// Of those, the ones that didn't match.
    pub segments_bad: u64,
    /// Mappings made: one, and one more each time the sealed bytes outgrew the mapping (the [module docs](self)).
    pub mappings: u64,
}

#[derive(Debug, Default)]
struct Counters {
    checked: AtomicU64,
    bad: AtomicU64,
}

/// A read-only shared mapping of `cap` bytes of a file, from its start; pages past the file's end are never read.
struct Mapping {
    ptr: NonNull<u8>,
    cap: usize,
}

// SAFETY: the mapping is read only and never written through; its pages are shared with the page cache and the
// format's writers only append to the file (the module docs), so any thread may read them.
#[expect(unsafe_code, reason = "a read-only mapping is shared between threads")]
unsafe impl Send for Mapping {}
// SAFETY: as for Send: nothing writes through the mapping.
#[expect(unsafe_code, reason = "a read-only mapping is shared between threads")]
unsafe impl Sync for Mapping {}

impl Mapping {
    /// `cap` bytes of `file` mapped from its start; on Unix `cap` may reach past the file's end.
    fn new(file: &File, cap: usize) -> io::Result<Self> {
        Ok(Self {
            ptr: sys::map(file, cap)?,
            cap,
        })
    }

    /// The bytes at `range` of the file; None past the mapping. The caller asks only for sealed bytes.
    fn bytes(&self, range: Range<usize>) -> Option<&[u8]> {
        if range.start > range.end || range.end > self.cap {
            return None;
        }
        // SAFETY: the range lies within the mapping (checked above) and below the file's sealed length (the
        // caller's invariant), so its pages are file pages no writer of the format cuts or changes; the mapping lives
        // as long as `self`.
        #[expect(unsafe_code, reason = "a slice of the mapping")]
        let s =
            unsafe { core::slice::from_raw_parts(self.ptr.as_ptr().add(range.start), range.len()) };
        Some(s)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        sys::unmap(self.ptr, self.cap);
    }
}

/// What a [MappedBytes] borrows from: the mapping, or the decoded payloads of an lz4 column.
enum Backing {
    Map(Mapping),
    Decoded(Box<[u8]>),
}

impl Backing {
    fn bytes(&self, range: Range<usize>) -> Option<&[u8]> {
        match self {
            Self::Map(m) => m.bytes(range),
            Self::Decoded(d) => d.get(range),
        }
    }
}

/// Bytes read in place: a slice of the mapping (or of a chunk's decoded payloads) and the hold that keeps it alive.
///
/// Cloning it, or taking its [hold](Self::hold), allocates nothing.
#[derive(Clone)]
pub struct MappedBytes {
    backing: Arc<Backing>,
    bytes: NonNull<[u8]>,
}

// SAFETY: the bytes are read only and the backing they point into is Send and Sync and held by the Arc beside them.
#[expect(unsafe_code, reason = "a slice of a shared read-only backing")]
unsafe impl Send for MappedBytes {}
// SAFETY: as for Send.
#[expect(unsafe_code, reason = "a slice of a shared read-only backing")]
unsafe impl Sync for MappedBytes {}

impl MappedBytes {
    /// `range` of `backing`; None past its end.
    fn of(backing: &Arc<Backing>, range: Range<usize>) -> Option<Self> {
        let bytes = NonNull::from(backing.bytes(range)?);
        Some(Self {
            backing: Arc::clone(backing),
            bytes,
        })
    }

    /// The hold alone: while it lives, the bytes stay where the slice's pointer says. For code that frees a buffer
    /// through a callback, such as a decoder's reference-counted packet buffer.
    pub fn hold(&self) -> Arc<dyn Any + Send + Sync> {
        let hold: Arc<dyn Any + Send + Sync> = Arc::<Backing>::clone(&self.backing);
        hold
    }
}

impl core::ops::Deref for MappedBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the pointer was made from a slice of `backing`, which the Arc keeps alive and never changes
        #[expect(unsafe_code, reason = "the slice MappedBytes::of took")]
        let s = unsafe { self.bytes.as_ref() };
        s
    }
}

impl AsRef<[u8]> for MappedBytes {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl fmt::Debug for MappedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedBytes")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

/// A segment not looked at yet.
const UNKNOWN: u8 = 0;
/// A segment that matches its CRC.
const GOOD: u8 = 1;
/// A segment that doesn't.
const BAD: u8 = 2;

/// What is known of the segments of one chunk's payload: kept by the tape per chunk, so each is checked once.
struct Segments {
    /// The CRC the head states for each segment
    crcs: Box<[u32]>,
    state: Box<[AtomicU8]>,
}

impl Segments {
    fn of(chunk: &Chunk<'_>) -> Self {
        let n = chunk.segment_count();
        let unchecked = chunk.is_unchecked();
        Self {
            crcs: (0..n).map(|i| chunk.segment_crc(i).unwrap_or(0)).collect(),
            state: (0..n)
                .map(|_| AtomicU8::new(if unchecked { GOOD } else { UNKNOWN }))
                .collect(),
        }
    }

    fn same_crcs(&self, chunk: &Chunk<'_>) -> bool {
        self.crcs.len() == chunk.segment_count()
            && self
                .crcs
                .iter()
                .enumerate()
                .all(|(i, c)| chunk.segment_crc(i) == Some(*c))
    }
}

/// How a chunk's item payloads are found.
enum Items {
    /// No payload columns: every payload is empty
    Empty,
    /// The payloads column read in place: each item's bytes in the payload
    InPlace(Box<[Range<usize>]>),
    /// The payloads column decoded once: each item's bytes in the decoded bytes
    Decoded {
        bytes: Arc<Backing>,
        places: Box<[Range<usize>]>,
    },
}

/// A chunk of a [MappedTape], read in place: its items' payloads as [MappedBytes].
pub struct MappedChunk {
    path: Arc<Path>,
    offset: u64,
    head: ChunkHead,
    map: Arc<Backing>,
    /// The block's bytes in the mapping
    block: Range<usize>,
    /// Where the payload starts in the mapping, and its length
    payload_at: usize,
    payload_len: usize,
    seg_len: usize,
    segments: Arc<Segments>,
    counters: Arc<Counters>,
    items: Items,
}

impl fmt::Debug for MappedChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedChunk")
            .field("offset", &self.offset)
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

impl MappedChunk {
    /// Where the chunk's block starts in the file.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The chunk's head.
    pub fn head(&self) -> ChunkHead {
        self.head
    }

    /// The number of its first item on the track (its first sample's, in a series).
    pub fn first_item(&self) -> ItemNum {
        self.head.first_item
    }

    /// Items in the chunk (samples, in a series).
    pub fn len(&self) -> usize {
        usize::try_from(self.head.count).unwrap_or(usize::MAX)
    }

    /// Always false: a chunk has an item at least.
    pub fn is_empty(&self) -> bool {
        self.head.count == 0
    }

    /// The chunk read in place, its head checked again (a CRC over the head). Every column but an events chunk's
    /// payloads read in place was checked when the chunk was opened; those payloads are checked by [Self::item].
    /// Refused only when the head no longer reads: the file was changed under the mapping.
    pub fn chunk(&self) -> Result<Chunk<'_>, MapError> {
        let refused = |error| MapError::Block {
            path: Arc::clone(&self.path),
            offset: self.offset,
            error,
        };
        let bytes = self.map.bytes(self.block.clone()).unwrap_or_default();
        Block::read_unverified(bytes)
            .map_err(refused)?
            .chunk()
            .ok_or(refused(BlockError::NotChunk))
    }

    /// The payload of item `i` (0 is [Self::first_item]), checking the segments it lies in that weren't checked yet.
    /// Allocates nothing.
    pub fn item(&self, i: usize) -> Result<MappedBytes, MapError> {
        let no_item = || MapError::NoItem {
            offset: self.offset,
            index: i,
            count: self.len(),
        };
        if i >= self.len() {
            return Err(no_item());
        }
        let (backing, range) = match &self.items {
            Items::Empty => (&self.map, self.payload_at..self.payload_at),
            Items::InPlace(places) => {
                let r = places.get(i).ok_or_else(no_item)?;
                self.check(r.clone())?;
                (&self.map, self.shift(r.clone()).ok_or_else(no_item)?)
            }
            Items::Decoded { bytes, places } => (bytes, places.get(i).ok_or_else(no_item)?.clone()),
        };
        MappedBytes::of(backing, range).ok_or_else(no_item)
    }

    /// The bytes of the first column of `kind` (and `param`), in place, after the segments they lie in are checked;
    /// None when the chunk has no such column. The [PAYLOAD_PADDING](ww_tape::chunk::PAYLOAD_PADDING) bytes after
    /// them are checked too, which a codec may load past a column's end.
    pub fn column(&self, kind: ColumnKind, param: u16) -> Result<Option<MappedBytes>, MapError> {
        let Some(c) = self.chunk()?.find(kind, param) else {
            return Ok(None);
        };
        self.check(padded(&c, self.payload_len))?;
        let range = c.offset..c.offset.saturating_add(c.bytes.len());
        Ok(self
            .shift(range)
            .and_then(|r| MappedBytes::of(&self.map, r)))
    }

    /// `range` of the payload as a range of the mapping.
    fn shift(&self, range: Range<usize>) -> Option<Range<usize>> {
        Some(self.payload_at.checked_add(range.start)?..self.payload_at.checked_add(range.end)?)
    }

    /// Check the segments `range` of the payload lies in, each once: [MapError::Segment] for the first bad one.
    fn check(&self, range: Range<usize>) -> Result<(), MapError> {
        let Some(last_byte) = range.end.checked_sub(1).filter(|_| !range.is_empty()) else {
            return Ok(());
        };
        // a segment is 4 KiB at least (SEGMENT_SHIFT_MIN)
        let first = range.start.checked_div(self.seg_len).unwrap_or(0);
        let last = last_byte.checked_div(self.seg_len).unwrap_or(0);
        for s in first..=last {
            let Some(state) = self.segments.state.get(s) else {
                break;
            };
            let known = match state.load(Ordering::Acquire) {
                UNKNOWN => {
                    let good = self.segment_good(s);
                    self.counters.checked.fetch_add(1, Ordering::Relaxed);
                    if !good {
                        self.counters.bad.fetch_add(1, Ordering::Relaxed);
                    }
                    let v = if good { GOOD } else { BAD };
                    state.store(v, Ordering::Release);
                    v
                }
                v => v,
            };
            if known != GOOD {
                return Err(MapError::Segment {
                    path: Arc::clone(&self.path),
                    offset: self.offset,
                    segment: s,
                });
            }
        }
        Ok(())
    }

    /// Whether segment `s` matches the CRC its head states.
    fn segment_good(&self, s: usize) -> bool {
        let start = s.saturating_mul(self.seg_len);
        let end = start.saturating_add(self.seg_len).min(self.payload_len);
        let bytes = self
            .shift(start..end)
            .and_then(|r| self.map.bytes(r))
            .unwrap_or_default();
        self.segments
            .crcs
            .get(s)
            .is_some_and(|c| Crc32c.checksum(bytes) == *c)
    }
}

/// The bytes of `column` in its payload of `payload_len` bytes, with the padding a codec may load after it.
fn padded(column: &Column<'_>, payload_len: usize) -> Range<usize> {
    let end = column
        .offset
        .saturating_add(column.bytes.len())
        .saturating_add(ww_tape::chunk::PAYLOAD_PADDING)
        .min(payload_len);
    column.offset..end
}

/// The file as last looked at: what tells a refresh whether to read it again.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Seen {
    len: u64,
    modified: Option<SystemTime>,
}

impl Seen {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

/// A tape file mapped into memory, see the [module docs](self).
pub struct MappedTape {
    path: Arc<Path>,
    file: File,
    /// The file mapped, which its path must still name
    id: FileId,
    reader: TapeReader<FileSource>,
    seen: Seen,
    sealed: u64,
    map: Option<Arc<Backing>>,
    mappings: u64,
    /// What is known of each chunk's segments, by the chunk's offset
    segments: BTreeMap<u64, Arc<Segments>>,
    counters: Arc<Counters>,
    head_buf: Vec<u8>,
    refused: bool,
}

impl fmt::Debug for MappedTape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedTape")
            .field("path", &self.path)
            .field("sealed", &self.sealed)
            .finish_non_exhaustive()
    }
}

impl MappedTape {
    /// The file at `path`, its pieces found and its sealed bytes mapped.
    pub fn open(path: &Path) -> Result<Self, MapError> {
        let src = FileSource::open(path).map_err(MapError::Fs)?;
        let meta = src.metadata().map_err(MapError::Fs)?;
        if !meta.is_file() {
            return Err(MapError::Fs(FsError::NotAFile(path.to_path_buf())));
        }
        let path: Arc<Path> = Arc::from(path);
        let file = src.try_clone_file().map_err(MapError::Fs)?;
        let id = FileId::of_file(&file, &meta).map_err(|error| {
            MapError::Fs(FsError::Io {
                what: "reading the file's identity",
                path: path.to_path_buf(),
                error,
            })
        })?;
        let reader = TapeReader::open(src).map_err(|error| MapError::Read {
            path: Arc::clone(&path),
            error,
        })?;
        let mut t = Self {
            path,
            file,
            id,
            reader,
            seen: Seen::of(&meta),
            sealed: 0,
            map: None,
            mappings: 0,
            segments: BTreeMap::new(),
            counters: Arc::default(),
            head_buf: Vec::new(),
            refused: false,
        };
        t.sealed = t.sealed_of()?;
        t.grow_map()?;
        Ok(t)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The reader of the file as the last open or refresh found it: its pieces, their index entries.
    pub fn reader(&self) -> &TapeReader<FileSource> {
        &self.reader
    }

    /// Bytes from the file's start that are read through the mapping: every closed piece, and the unclosed one up to
    /// the end of the last block its index or scan lists.
    pub fn sealed(&self) -> u64 {
        self.sealed
    }

    /// What was checked so far.
    pub fn stats(&self) -> MapStats {
        MapStats {
            segments_checked: self.counters.checked.load(Ordering::Relaxed),
            segments_bad: self.counters.bad.load(Ordering::Relaxed),
            mappings: self.mappings,
        }
    }

    /// Look at the file again: true when it grew and its pieces were read again, so chunks appended since are
    /// found. Refused, for good, when the file was replaced, cut or rewritten (the [module docs](self)).
    pub fn refresh(&mut self) -> Result<bool, MapError> {
        self.live()?;
        let r = self.look_again();
        if matches!(
            r,
            Err(MapError::Replaced { .. } | MapError::Shrunk { .. } | MapError::Rewritten { .. })
        ) {
            self.refused = true;
        }
        r
    }

    fn look_again(&mut self) -> Result<bool, MapError> {
        let now = Seen::of(
            &self
                .file
                .metadata()
                .map_err(|e| self.io("reading the file's metadata", e))?,
        );
        let named =
            FileId::of_path(&self.path).map_err(|e| self.io("looking at the file's name", e))?;
        if named != self.id {
            return Err(MapError::Replaced {
                path: Arc::clone(&self.path),
            });
        }
        if now.len < self.seen.len {
            return Err(MapError::Shrunk {
                path: Arc::clone(&self.path),
                was: self.seen.len,
                now: now.len,
            });
        }
        if now == self.seen {
            return Ok(false);
        }
        let src = FileSource::from_file(
            self.file
                .try_clone()
                .map_err(|e| self.io("opening the file again", e))?,
            &self.path,
        );
        let reader = TapeReader::open(src).map_err(|error| MapError::Read {
            path: Arc::clone(&self.path),
            error,
        })?;
        let before = core::mem::replace(&mut self.reader, reader);
        let read = |error| MapError::Read {
            path: Arc::clone(&self.path),
            error,
        };
        for (i, p) in before.pieces().iter().enumerate() {
            let q = self.reader.pieces().iter().position(|q| q.start == p.start);
            let same = match q {
                Some(j) => {
                    let q = self.reader.pieces().get(j);
                    q.is_some_and(|q| q.end >= p.end.min(self.sealed))
                        && self.reader.head(j).map_err(read)? == before.head(i).map_err(read)?
                }
                None => false,
            };
            if !same {
                return Err(MapError::Rewritten {
                    path: Arc::clone(&self.path),
                    piece: p.start,
                });
            }
        }
        let sealed = self.sealed_of()?;
        if sealed < self.sealed {
            return Err(MapError::Rewritten {
                path: Arc::clone(&self.path),
                piece: before.pieces().last().map_or(0, |p| p.start),
            });
        }
        self.seen = now;
        let grew = sealed > self.sealed;
        self.sealed = sealed;
        self.grow_map()?;
        Ok(grew)
    }

    /// The chunk block of `entry` in piece `piece` of [Self::reader]: its head read and compared with the entry, then
    /// its columns but the in-place payloads checked through the mapping.
    pub fn chunk(&mut self, piece: usize, entry: &IndexEntry) -> Result<MappedChunk, MapError> {
        self.live()?;
        self.reader
            .read_chunk_head(piece, entry, &mut self.head_buf)
            .map_err(|error| MapError::Read {
                path: Arc::clone(&self.path),
                error,
            })?;
        let start = self
            .reader
            .pieces()
            .get(piece)
            .map(|p| p.start)
            .unwrap_or_default();
        let offset = start.saturating_add(entry.offset);
        let len = usize::try_from(entry.len).unwrap_or(usize::MAX);
        self.open_chunk(offset, len)
    }

    /// The chunk block at `offset` of the file, as [Self::chunk] opens it, for a caller that keeps chunk offsets of
    /// its own (an index of keyframes). Refused when no good chunk block starts there, or it reaches past the sealed
    /// bytes.
    pub fn chunk_at(&mut self, offset: u64) -> Result<MappedChunk, MapError> {
        self.live()?;
        let at = self.mapped(offset, HEADER_LEN)?;
        let header = self.bytes(at).unwrap_or_default();
        let len = ww_tape::block_len(header).map_err(|error| MapError::Block {
            path: Arc::clone(&self.path),
            offset,
            error,
        })?;
        self.open_chunk(offset, len)
    }

    fn open_chunk(&mut self, offset: u64, len: usize) -> Result<MappedChunk, MapError> {
        let block = self.mapped(offset, len)?;
        let map = self.map.clone().ok_or_else(|| self.unsealed(offset))?;
        let bytes = map
            .bytes(block.clone())
            .ok_or_else(|| self.unsealed(offset))?;
        let refused = |error| MapError::Block {
            path: Arc::clone(&self.path),
            offset,
            error,
        };
        let b = Block::read_unverified(bytes).map_err(refused)?;
        let chunk = b
            .chunk()
            .filter(|_| matches!(b.kind, BlockKind::Events | BlockKind::Series))
            .ok_or(refused(BlockError::NotChunk))?;
        let segments = match self.segments.get(&offset) {
            Some(s) if s.same_crcs(&chunk) => Arc::clone(s),
            Some(_) => {
                self.refused = true;
                return Err(MapError::Rewritten {
                    path: Arc::clone(&self.path),
                    piece: offset,
                });
            }
            None => {
                let s = Arc::new(Segments::of(&chunk));
                self.segments.insert(offset, Arc::clone(&s));
                s
            }
        };
        let payload_at = block.start.saturating_add(chunk.payload_offset());
        let mut out = MappedChunk {
            path: Arc::clone(&self.path),
            offset,
            head: chunk.head(),
            map: Arc::clone(&map),
            block,
            payload_at,
            payload_len: chunk.payload().len(),
            seg_len: chunk.segment_len(),
            segments,
            counters: Arc::clone(&self.counters),
            items: Items::Empty,
        };
        let in_place = |c: &Column<'_>| {
            b.kind == BlockKind::Events
                && c.kind == ColumnKind::Payloads
                && coder(c.codec).is_none()
        };
        for c in chunk.columns() {
            if !in_place(&c) {
                out.check(padded(&c, out.payload_len))?;
            }
        }
        if b.kind == BlockKind::Events {
            out.items = items_of(&chunk).map_err(|error| MapError::Payloads {
                path: Arc::clone(&self.path),
                offset,
                error,
            })?;
        }
        Ok(out)
    }

    /// The range of the mapping holding `len` bytes from `offset`: [MapError::Unsealed] past the sealed bytes.
    fn mapped(&self, offset: u64, len: usize) -> Result<Range<usize>, MapError> {
        let end = u64::try_from(len)
            .ok()
            .and_then(|l| offset.checked_add(l))
            .filter(|end| *end <= self.sealed)
            .ok_or_else(|| self.unsealed(offset))?;
        let start = usize::try_from(offset)
            .ok()
            .ok_or_else(|| self.unsealed(offset))?;
        let end = usize::try_from(end)
            .ok()
            .ok_or_else(|| self.unsealed(offset))?;
        Ok(start..end)
    }

    fn bytes(&self, range: Range<usize>) -> Option<&[u8]> {
        self.map.as_ref()?.bytes(range)
    }

    fn unsealed(&self, offset: u64) -> MapError {
        MapError::Unsealed {
            path: Arc::clone(&self.path),
            offset,
        }
    }

    fn io(&self, what: &'static str, error: io::Error) -> MapError {
        MapError::Fs(FsError::Io {
            what,
            path: self.path.to_path_buf(),
            error,
        })
    }

    fn live(&self) -> Result<(), MapError> {
        if self.refused {
            return Err(MapError::Refused {
                path: Arc::clone(&self.path),
            });
        }
        Ok(())
    }

    /// The sealed bytes of the pieces the reader found: a piece followed by another, or closed, to its end; the last
    /// piece, unclosed, to its last close or the end of the last block it lists, whichever is later.
    fn sealed_of(&self) -> Result<u64, MapError> {
        let pieces = self.reader.pieces();
        let Some((last, before)) = pieces.split_last() else {
            return Ok(0);
        };
        let mut sealed = before.last().map_or(0, |p| p.end);
        if last.is_closed() {
            return Ok(last.end);
        }
        if let Some(end) = last.closed_end() {
            sealed = sealed.max(end);
        }
        let i = pieces.len().saturating_sub(1);
        let entries = self.reader.entries(i).map_err(|error| MapError::Read {
            path: Arc::clone(&self.path),
            error,
        })?;
        for e in &entries {
            let end = last
                .start
                .saturating_add(e.offset)
                .saturating_add(u64::from(e.len));
            sealed = sealed.max(end.min(last.end));
        }
        Ok(sealed)
    }

    /// Map the file anew when the sealed bytes outgrew the mapping, with the room the system's mapping takes.
    fn grow_map(&mut self) -> Result<(), MapError> {
        let need = usize::try_from(self.sealed)
            .ok()
            .ok_or_else(|| self.map_error(io::ErrorKind::FileTooLarge.into()))?;
        let cap = match self.map.as_deref() {
            Some(Backing::Map(m)) => m.cap,
            _ => 0,
        };
        if need == 0 || need <= cap {
            return Ok(());
        }
        let m = Mapping::new(&self.file, sys::room(need)).map_err(|e| self.map_error(e))?;
        self.map = Some(Arc::new(Backing::Map(m)));
        self.mappings = self.mappings.saturating_add(1);
        Ok(())
    }

    fn map_error(&self, error: io::Error) -> MapError {
        MapError::Map {
            path: Arc::clone(&self.path),
            error,
        }
    }
}

/// Where each item's payload lies in an events chunk whose payload columns' segments were checked (all but an
/// in-place payloads column): in the payload for a column read in place, in the decoded bytes for one decoded.
fn items_of(chunk: &Chunk<'_>) -> Result<Items, PayloadsError> {
    let Some(p) = Payloads::read(chunk)? else {
        return Ok(Items::Empty);
    };
    let in_place = chunk
        .columns()
        .find(|c| c.kind == ColumnKind::Payloads)
        .is_some_and(|c| coder(c.codec).is_none());
    if in_place {
        // a column read in place: each item's bytes are a slice of the payload
        let base = chunk.payload().as_ptr().addr();
        let in_payload = |bytes: &[u8]| {
            let start = bytes.as_ptr().addr().checked_sub(base)?;
            let end = start.checked_add(bytes.len())?;
            (end <= chunk.payload().len()).then_some(start..end)
        };
        let places: Option<Box<[Range<usize>]>> = p.iter().map(|it| in_payload(it.bytes)).collect();
        return places
            .map(Items::InPlace)
            .ok_or(PayloadsError::Missing(ColumnKind::Payloads));
    }
    // decoded: the items' bytes back to back, as the column decoded them
    let mut bytes = Vec::new();
    let mut places = Vec::with_capacity(p.len());
    for it in &p {
        let start = bytes.len();
        bytes.extend_from_slice(it.bytes);
        places.push(start..bytes.len());
    }
    Ok(Items::Decoded {
        bytes: Arc::new(Backing::Decoded(bytes.into_boxed_slice())),
        places: places.into_boxed_slice(),
    })
}
