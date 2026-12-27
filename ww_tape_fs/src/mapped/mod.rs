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
//! **Other sources.** A tape maps a file of this machine by its path unless it is given another [MapSource]
//! ([MappedTape::over]), such as a file of another machine whose bytes a cache on this one collects. Such a file may
//! lack bytes, so each read asks for its range before it touches the pages. What is not here is waited for, or the
//! read fails with the source's own error ([MapError::source_error]). That error says nothing about the segment, which
//! is checked once its bytes are here. Bytes that are here but not in the file are copied instead of mapped.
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
use core::any::Any;
use core::fmt;
use core::ops::Range;
use core::ptr::NonNull;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use ww_tape::chunk::Column;
use ww_tape::index::IndexEntry;
use ww_tape::payloads::{Payloads, PayloadsError, coder};
use ww_tape::{
    Block, BlockError, BlockKind, ByteSource, CHUNK_HEAD_PREFIX, Chunk, ChunkHead, ColumnKind,
    HEADER_LEN, ItemNum, ReadError, TapeReader,
};
use ww_tape_codecs::crc32c::Crc32c;

use crate::sink::{FileSource, FsError};

mod source;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

pub use source::{Look, MapSource};

/// Bytes a mapping reserves past the sealed bytes at least, on Unix.
///
/// A growing file needs a new mapping rarely: the room doubles with the file beyond this. A mapping on Windows covers
/// the sealed bytes exactly.
pub const MAP_ROOM_MIN: usize = 64 << 20;

/// Why a mapped tape can't be read on. `E` is the error of what is mapped ([MapSource]).
#[derive(Debug)]
#[non_exhaustive]
pub enum MapError<E = FsError> {
    /// Opening the file, looking at it or bringing its bytes failed.
    Fs(E),
    /// Mapping the file failed.
    Map { path: Arc<Path>, error: io::Error },
    /// The reader can't find the pieces, the index or a chunk's head.
    Read {
        path: Arc<Path>,
        error: ReadError<E>,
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

impl<E> MapError<E> {
    /// The error of the bytes' source, when that is why: the file could not be read, or its bytes are not here yet.
    pub fn source_error(&self) -> Option<&E> {
        match self {
            Self::Fs(e)
            | Self::Read {
                error: ReadError::Source(e),
                ..
            } => Some(e),
            _ => None,
        }
    }
}

impl<E: fmt::Debug + fmt::Display> fmt::Display for MapError<E> {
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

impl<E: core::error::Error + 'static> core::error::Error for MapError<E> {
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
    /// [MapSource::keep]
    _keep: Option<Arc<dyn Any + Send + Sync>>,
}

// SAFETY: the mapping is read only and never written through; its pages are shared with the page cache and the
// format's writers only append to the file (the module docs), so any thread may read them.
#[expect(unsafe_code, reason = "a read-only mapping is shared between threads")]
unsafe impl Send for Mapping {}
// SAFETY: as for Send: nothing writes through the mapping.
#[expect(unsafe_code, reason = "a read-only mapping is shared between threads")]
unsafe impl Sync for Mapping {}

impl Mapping {
    /// `cap` bytes of the file of `source` mapped from its start; on Unix `cap` may reach past the file's end.
    fn new(source: &impl MapSource, cap: usize) -> io::Result<Self> {
        Ok(Self {
            ptr: sys::map(source.file(), cap)?,
            cap,
            _keep: source.keep(),
        })
    }

    /// The bytes at `range` of the file; None past the mapping. The caller asks only for sealed bytes.
    ///
    /// The slice may span pages whose bytes are not here ([MapSource]). The caller reads none of them before
    /// [MapSource::bring] said that they lie in the file.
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

/// What a [MappedBytes] borrows from.
enum Backing {
    Map(Mapping),
    /// Bytes in memory: the decoded payloads of an lz4 column, or bytes that are not in the file mapped.
    Owned(Box<[u8]>),
}

impl Backing {
    fn bytes(&self, range: Range<usize>) -> Option<&[u8]> {
        match self {
            Self::Map(m) => m.bytes(range),
            Self::Owned(d) => d.get(range),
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
pub struct MappedChunk<S = FileSource> {
    source: Arc<S>,
    path: Arc<Path>,
    offset: u64,
    head: ChunkHead,
    /// The mapping, or the block alone when it is not in the file
    map: Arc<Backing>,
    /// The block's bytes in `map`
    block: Range<usize>,
    /// The whole block, once [Self::chunk] needed bytes that are not in the file
    whole: OnceLock<Box<[u8]>>,
    /// Where the payload starts in `map`, and its length
    payload_at: usize,
    payload_len: usize,
    seg_len: usize,
    segments: Arc<Segments>,
    counters: Arc<Counters>,
    items: Items,
}

impl<S> fmt::Debug for MappedChunk<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedChunk")
            .field("offset", &self.offset)
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

impl<S: MapSource> MappedChunk<S> {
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
    /// Refused only when the head no longer reads, as the file was changed under the mapping, or when the source
    /// doesn't have the bytes: the whole block is brought.
    pub fn chunk(&self) -> Result<Chunk<'_>, MapError<S::Error>> {
        if self.bring(0..self.block.len())? {
            return self.parsed();
        }
        let whole = match self.whole.get() {
            Some(whole) => whole,
            None => {
                let bytes = self.read(0..self.block.len())?;
                self.whole.get_or_init(|| bytes)
            }
        };
        self.chunk_of(whole)
    }

    /// The chunk on the mapping: its head and the columns checked at the open are here, other bytes may not be, and
    /// the block's CRC, which is not checked, may read as anything.
    fn parsed(&self) -> Result<Chunk<'_>, MapError<S::Error>> {
        self.chunk_of(self.map.bytes(self.block.clone()).unwrap_or_default())
    }

    fn chunk_of<'b>(&self, bytes: &'b [u8]) -> Result<Chunk<'b>, MapError<S::Error>> {
        let refused = |error| MapError::Block {
            path: Arc::clone(&self.path),
            offset: self.offset,
            error,
        };
        Block::read_unverified(bytes)
            .map_err(refused)?
            .chunk()
            .ok_or(refused(BlockError::NotChunk))
    }

    /// Where the byte `at` of the block lies in the file.
    fn in_file(&self, at: usize) -> u64 {
        self.offset.saturating_add(crate::follow::wide(at))
    }

    /// `range` of the payload as a range of the block.
    fn in_block(&self, range: &Range<usize>) -> Range<usize> {
        let head = self.payload_at.saturating_sub(self.block.start);
        head.saturating_add(range.start)..head.saturating_add(range.end)
    }

    /// See that the bytes `range` of the block are here: true when they lie in `map`, false when they are to be read
    /// ([Self::read]).
    fn bring(&self, range: Range<usize>) -> Result<bool, MapError<S::Error>> {
        match &*self.map {
            Backing::Owned(_) => Ok(true),
            Backing::Map(_) => self
                .source
                .bring(self.in_file(range.start)..self.in_file(range.end))
                .map_err(MapError::Fs),
        }
    }

    /// The bytes `range` of the block, which lies within the sealed bytes, read past the mapping.
    fn read(&self, range: Range<usize>) -> Result<Box<[u8]>, MapError<S::Error>> {
        let mut bytes = vec![0; range.len()].into_boxed_slice();
        self.source
            .read_at(self.in_file(range.start), &mut bytes)
            .map_err(MapError::Fs)?;
        Ok(bytes)
    }

    /// The bytes `range` of the payload, their segments checked: a slice of `map`, or a copy where they are not in
    /// the file; None past the payload.
    fn checked(&self, range: Range<usize>) -> Result<Option<MappedBytes>, MapError<S::Error>> {
        if self.check(range.clone())? {
            let shifted = self.shift(range);
            return Ok(shifted.and_then(|r| MappedBytes::of(&self.map, r)));
        }
        let bytes = self.read(self.in_block(&range))?;
        let all = 0..bytes.len();
        Ok(MappedBytes::of(&Arc::new(Backing::Owned(bytes)), all))
    }

    /// The payload of item `i` (0 is [Self::first_item]), checking the segments it lies in that weren't checked yet.
    /// Allocates nothing, unless the bytes are not in the file mapped ([MapSource::bring]).
    pub fn item(&self, i: usize) -> Result<MappedBytes, MapError<S::Error>> {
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
                return self.checked(r.clone())?.ok_or_else(no_item);
            }
            Items::Decoded { bytes, places } => (bytes, places.get(i).ok_or_else(no_item)?.clone()),
        };
        MappedBytes::of(backing, range).ok_or_else(no_item)
    }

    /// The bytes of the first column of `kind` (and `param`), in place, after the segments they lie in are checked;
    /// None when the chunk has no such column. The [PAYLOAD_PADDING](ww_tape::chunk::PAYLOAD_PADDING) bytes after
    /// them are checked too, which a codec may load past a column's end.
    pub fn column(
        &self,
        kind: ColumnKind,
        param: u16,
    ) -> Result<Option<MappedBytes>, MapError<S::Error>> {
        let Some(c) = self.parsed()?.find(kind, param) else {
            return Ok(None);
        };
        self.check(padded(&c, self.payload_len))?;
        self.checked(c.offset..c.offset.saturating_add(c.bytes.len()))
    }

    /// `range` of the payload as a range of `map`.
    fn shift(&self, range: Range<usize>) -> Option<Range<usize>> {
        Some(self.payload_at.checked_add(range.start)?..self.payload_at.checked_add(range.end)?)
    }

    /// Check the segments `range` of the payload lies in, each once: [MapError::Segment] for the first bad one. True
    /// when they lie in `map`.
    ///
    /// The segments are brought first, all at once. One whose bytes don't come is not checked, and stays unknown.
    fn check(&self, range: Range<usize>) -> Result<bool, MapError<S::Error>> {
        let Some(last_byte) = range.end.checked_sub(1).filter(|_| !range.is_empty()) else {
            return Ok(true);
        };
        // a segment is 4 KiB at least (SEGMENT_SHIFT_MIN)
        let first = range.start.checked_div(self.seg_len).unwrap_or(0);
        let last = last_byte.checked_div(self.seg_len).unwrap_or(0);
        let whole = self.segment(first).start..self.segment(last).end;
        let in_map = self.bring(self.in_block(&whole))?;
        for s in first..=last {
            let Some(state) = self.segments.state.get(s) else {
                break;
            };
            let known = match state.load(Ordering::Acquire) {
                UNKNOWN => {
                    let good = self.segment_good(s, in_map)?;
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
        Ok(in_map)
    }

    /// The bytes of segment `s` in the payload.
    fn segment(&self, s: usize) -> Range<usize> {
        let start = s.saturating_mul(self.seg_len);
        start..start.saturating_add(self.seg_len).min(self.payload_len)
    }

    /// Whether segment `s`, which is here, matches the CRC its head states; an error when its bytes don't read.
    fn segment_good(&self, s: usize, in_map: bool) -> Result<bool, MapError<S::Error>> {
        let range = self.segment(s);
        let own;
        let bytes = if in_map {
            self.shift(range)
                .and_then(|r| self.map.bytes(r))
                .unwrap_or_default()
        } else {
            own = self.read(self.in_block(&range))?;
            &own
        };
        let crc = self.segments.crcs.get(s);
        Ok(crc.is_some_and(|c| Crc32c.checksum(bytes) == *c))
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

/// A tape file mapped into memory, see the [module docs](self). `S` is what it maps.
pub struct MappedTape<S: MapSource = FileSource> {
    source: Arc<S>,
    path: Arc<Path>,
    /// The file mapped, whose place no other may take
    id: S::Identity,
    reader: TapeReader<S>,
    /// The file as last looked at
    seen: Look,
    sealed: u64,
    map: Option<Arc<Backing>>,
    mappings: u64,
    /// What is known of each chunk's segments, by the chunk's offset
    segments: BTreeMap<u64, Arc<Segments>>,
    counters: Arc<Counters>,
    head_buf: Vec<u8>,
    refused: bool,
}

impl<S: MapSource> fmt::Debug for MappedTape<S> {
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
        if !src.metadata().map_err(MapError::Fs)?.is_file() {
            return Err(MapError::Fs(FsError::NotAFile(path.to_path_buf())));
        }
        Self::over(src)
    }
}

impl<S: MapSource> MappedTape<S> {
    /// The tape of `source`, its pieces found and its sealed bytes mapped.
    pub fn over(source: S) -> Result<Self, MapError<S::Error>> {
        let path: Arc<Path> = Arc::from(source.path());
        let seen = source.look().map_err(MapError::Fs)?;
        let id = source.identity().map_err(MapError::Fs)?;
        let reader = open_again(&source, &path)?;
        let mut t = Self {
            source: Arc::new(source),
            path,
            id,
            reader,
            seen,
            sealed: 0,
            map: None,
            mappings: 0,
            segments: BTreeMap::new(),
            counters: Arc::default(),
            head_buf: Vec::new(),
            refused: false,
        };
        let sealed = t.sealed_of(&t.reader)?;
        t.grow_map(sealed)?;
        t.sealed = sealed;
        Ok(t)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The reader of the file as the last open or refresh found it: its pieces, their index entries.
    pub fn reader(&self) -> &TapeReader<S> {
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
    pub fn refresh(&mut self) -> Result<bool, MapError<S::Error>> {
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

    fn look_again(&mut self) -> Result<bool, MapError<S::Error>> {
        let now = self.source.look().map_err(MapError::Fs)?;
        if self.source.is_replaced(&self.id).map_err(MapError::Fs)? {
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
        // the tape takes the new reader only once all of this is known: a read that fails on the way changes nothing
        let reader = open_again(&*self.source, &self.path)?;
        let read = |error| self.read_error(error);
        for (i, p) in self.reader.pieces().iter().enumerate() {
            let q = reader.pieces().iter().position(|q| q.start == p.start);
            let same = match q {
                Some(j) => {
                    let q = reader.pieces().get(j);
                    q.is_some_and(|q| q.end >= p.end.min(self.sealed))
                        && reader.head(j).map_err(read)? == self.reader.head(i).map_err(read)?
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
        let sealed = self.sealed_of(&reader)?;
        if sealed < self.sealed {
            return Err(MapError::Rewritten {
                path: Arc::clone(&self.path),
                piece: self.reader.pieces().last().map_or(0, |p| p.start),
            });
        }
        self.grow_map(sealed)?;
        self.reader = reader;
        self.seen = now;
        let grew = sealed > self.sealed;
        self.sealed = sealed;
        Ok(grew)
    }

    /// The chunk block of `entry` in piece `piece` of [Self::reader]: its head read and compared with the entry, then
    /// its columns but the in-place payloads checked through the mapping.
    pub fn chunk(
        &mut self,
        piece: usize,
        entry: &IndexEntry,
    ) -> Result<MappedChunk<S>, MapError<S::Error>> {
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
    pub fn chunk_at(&mut self, offset: u64) -> Result<MappedChunk<S>, MapError<S::Error>> {
        self.live()?;
        let at = self.mapped(offset, HEADER_LEN)?;
        let mut own = [0; HEADER_LEN];
        let header = if self.bring(offset, 0..HEADER_LEN)? {
            self.bytes(at).unwrap_or_default()
        } else {
            let read = self.source.read_at(offset, &mut own);
            read.map_err(MapError::Fs)?;
            &own
        };
        let len = ww_tape::block_len(header).map_err(|error| MapError::Block {
            path: Arc::clone(&self.path),
            offset,
            error,
        })?;
        self.open_chunk(offset, len)
    }

    /// See that the bytes `range` of the block at `offset` are here; whether they lie in the file mapped.
    fn bring(&self, offset: u64, range: Range<usize>) -> Result<bool, MapError<S::Error>> {
        let at = |n: usize| offset.saturating_add(crate::follow::wide(n));
        self.source
            .bring(at(range.start)..at(range.end))
            .map_err(MapError::Fs)
    }

    fn open_chunk(
        &mut self,
        offset: u64,
        len: usize,
    ) -> Result<MappedChunk<S>, MapError<S::Error>> {
        let block = self.mapped(offset, len)?;
        let map = self.map.clone().ok_or_else(|| self.unsealed(offset))?;
        if let Some(chunk) = self.chunk_on(offset, &map, block)? {
            return Ok(chunk);
        }
        // what the open reads is here and not in the file: the block, which lies within the sealed bytes, is copied
        let mut bytes = vec![0; len].into_boxed_slice();
        let read = self.source.read_at(offset, &mut bytes);
        read.map_err(MapError::Fs)?;
        self.chunk_on(offset, &Arc::new(Backing::Owned(bytes)), 0..len)?
            .ok_or_else(|| self.unsealed(offset))
    }

    /// The chunk block at `offset`, whose bytes are `block` of `map`; None when what is read of it here is not in the
    /// file mapped.
    fn chunk_on(
        &mut self,
        offset: u64,
        map: &Arc<Backing>,
        block: Range<usize>,
    ) -> Result<Option<MappedChunk<S>>, MapError<S::Error>> {
        let owned = matches!(**map, Backing::Owned(_));
        let here = |range| {
            if owned {
                Ok(true)
            } else {
                self.bring(offset, range)
            }
        };
        let prefix = block.len().min(CHUNK_HEAD_PREFIX);
        if !here(0..prefix)? {
            return Ok(None);
        }
        let bytes = map
            .bytes(block.clone())
            .ok_or_else(|| self.unsealed(offset))?;
        // a block that is no chunk is read whole to say what is wrong with it
        let head_len = ChunkHead::head_len(bytes.get(..prefix).unwrap_or(bytes));
        let head_len = head_len.unwrap_or(block.len());
        if !here(0..head_len.min(block.len()))? {
            return Ok(None);
        }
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
            source: Arc::clone(&self.source),
            path: Arc::clone(&self.path),
            offset,
            head: chunk.head(),
            map: Arc::clone(map),
            block,
            whole: OnceLock::new(),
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
        // asked for together, so that they come together
        let all = chunk
            .columns()
            .filter(|c| !in_place(c))
            .map(|c| padded(&c, out.payload_len))
            .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end));
        if let Some(all) = all
            && !out.bring(out.in_block(&all))?
        {
            return Ok(None);
        }
        for c in chunk.columns() {
            if !in_place(&c) && !out.check(padded(&c, out.payload_len))? {
                return Ok(None);
            }
        }
        if b.kind == BlockKind::Events {
            out.items = items_of(&chunk).map_err(|error| MapError::Payloads {
                path: Arc::clone(&self.path),
                offset,
                error,
            })?;
        }
        Ok(Some(out))
    }

    /// The range of the mapping holding `len` bytes from `offset`: [MapError::Unsealed] past the sealed bytes.
    fn mapped(&self, offset: u64, len: usize) -> Result<Range<usize>, MapError<S::Error>> {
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

    fn unsealed(&self, offset: u64) -> MapError<S::Error> {
        MapError::Unsealed {
            path: Arc::clone(&self.path),
            offset,
        }
    }

    fn read_error(&self, error: ReadError<S::Error>) -> MapError<S::Error> {
        MapError::Read {
            path: Arc::clone(&self.path),
            error,
        }
    }

    fn live(&self) -> Result<(), MapError<S::Error>> {
        if self.refused {
            return Err(MapError::Refused {
                path: Arc::clone(&self.path),
            });
        }
        Ok(())
    }

    /// The sealed bytes of the pieces `reader` found: a piece followed by another, or closed, to its end; the last
    /// piece, unclosed, to its last close or the end of the last block it lists, whichever is later.
    fn sealed_of(&self, reader: &TapeReader<S>) -> Result<u64, MapError<S::Error>> {
        let pieces = reader.pieces();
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
        let entries = reader.entries(i).map_err(|e| self.read_error(e))?;
        for e in &entries {
            let end = last
                .start
                .saturating_add(e.offset)
                .saturating_add(u64::from(e.len));
            sealed = sealed.max(end.min(last.end));
        }
        Ok(sealed)
    }

    /// Map the file anew when `sealed` bytes outgrow the mapping, with the room the system's mapping takes.
    fn grow_map(&mut self, sealed: u64) -> Result<(), MapError<S::Error>> {
        self.source.reserve(sealed).map_err(MapError::Fs)?;
        let need = usize::try_from(sealed)
            .ok()
            .ok_or_else(|| self.map_error(io::ErrorKind::FileTooLarge.into()))?;
        let cap = match self.map.as_deref() {
            Some(Backing::Map(m)) => m.cap,
            _ => 0,
        };
        if need == 0 || need <= cap {
            return Ok(());
        }
        let m = Mapping::new(&*self.source, sys::room(need)).map_err(|e| self.map_error(e))?;
        self.map = Some(Arc::new(Backing::Map(m)));
        self.mappings = self.mappings.saturating_add(1);
        Ok(())
    }

    fn map_error(&self, error: io::Error) -> MapError<S::Error> {
        MapError::Map {
            path: Arc::clone(&self.path),
            error,
        }
    }
}

/// A reader of the bytes of `source` as they are now, called `path` in its error.
fn open_again<S: MapSource>(
    source: &S,
    path: &Arc<Path>,
) -> Result<TapeReader<S>, MapError<S::Error>> {
    TapeReader::open(source.again().map_err(MapError::Fs)?).map_err(|error| MapError::Read {
        path: Arc::clone(path),
        error,
    })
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
        bytes: Arc::new(Backing::Owned(bytes.into_boxed_slice())),
        places: places.into_boxed_slice(),
    })
}
