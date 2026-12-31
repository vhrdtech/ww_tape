//! [Transport]: what the application brings, and what it says about the files it reads.

use core::error::Error;
use core::fmt;
use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use exact_units::Bytes;

use crate::blocks::wide;

/// Most files a listing may name.
pub const FILES_LISTED_MAX: usize = 1 << 16;
/// Most bytes a listed file's name may have.
pub const NAME_LEN_MAX: usize = 4096;
/// Most bytes a [Generation] may have.
pub const GENERATION_LEN_MAX: usize = 256;
/// The longest file a listing may name, 16 TiB.
pub const FILE_LEN_MAX: u64 = 1 << 44;

/// What tells the bytes under one name from those that replaced them, such as after a compaction.
///
/// The home chooses it and this crate only compares it. While it stays the same, a byte once below the final length
/// never changes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(Vec<u8>);

impl Generation {
    /// The generation the home names by `token`.
    pub fn new(token: impl Into<Vec<u8>>) -> Self {
        Self(token.into())
    }

    /// The home's token.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A file at the home, as a [Listing] names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedFile {
    /// The name the home gave it. It is never used as a path here.
    pub name: String,
    /// Which bytes the name stands for in this listing.
    pub generation: Generation,
    /// Up to which byte the file is final: those bytes never change in this generation.
    pub len: u64,
    /// Whether the file is closed: it grows no more.
    pub closed: bool,
}

/// Which state of the home a [Listing] shows. The home chooses it and this crate only hands it back.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeMark(pub u64);

/// The files at the home.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub files: Vec<ListedFile>,
    /// What [Transport::changed] is asked with, to hear of what came after this listing.
    pub mark: ChangeMark,
}

/// Why a [Listing] is refused: it breaks a cap or names a file twice.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListingRefused {
    /// More files than [FILES_LISTED_MAX].
    Files(usize),
    /// A name of this many bytes, past [NAME_LEN_MAX].
    Name(usize),
    /// The generation of the file named is longer than [GENERATION_LEN_MAX].
    Generation(String),
    /// The file named is longer than [FILE_LEN_MAX].
    Len { name: String, len: u64 },
    /// Two files of this name.
    Twice(String),
}

/// A length in memory, printed with its unit.
fn bytes(len: usize) -> Bytes<u64> {
    Bytes::new(wide(len))
}

impl fmt::Display for ListingRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Files(n) => write!(f, "{n} files, at most {FILES_LISTED_MAX}"),
            Self::Name(n) => write!(
                f,
                "a name of {}, at most {}",
                bytes(*n),
                bytes(NAME_LEN_MAX)
            ),
            Self::Generation(name) => {
                write!(
                    f,
                    "{name:?}: a generation longer than {}",
                    bytes(GENERATION_LEN_MAX)
                )
            }
            Self::Len { name, len } => {
                write!(
                    f,
                    "{name:?}: {} long, at most {}",
                    Bytes::new(*len),
                    Bytes::new(FILE_LEN_MAX)
                )
            }
            Self::Twice(name) => write!(f, "{name:?} is listed twice"),
        }
    }
}

impl Error for ListingRefused {}

impl Listing {
    /// Refuse a listing past the caps or with a name twice.
    pub(crate) fn check(&self) -> Result<(), ListingRefused> {
        if self.files.len() > FILES_LISTED_MAX {
            return Err(ListingRefused::Files(self.files.len()));
        }
        let mut names = BTreeSet::new();
        for file in &self.files {
            if file.name.len() > NAME_LEN_MAX {
                return Err(ListingRefused::Name(file.name.len()));
            }
            if file.generation.as_bytes().len() > GENERATION_LEN_MAX {
                return Err(ListingRefused::Generation(file.name.clone()));
            }
            if file.len > FILE_LEN_MAX {
                return Err(ListingRefused::Len {
                    name: file.name.clone(),
                    len: file.len,
                });
            }
            if !names.insert(file.name.as_str()) {
                return Err(ListingRefused::Twice(file.name.clone()));
            }
        }
        Ok(())
    }

    /// The file of this name.
    pub fn file(&self, name: &str) -> Option<&ListedFile> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// Why a transport brought nothing.
///
/// Damage of a tape is never told this way: a tape's own checks find it in the bytes.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum TransportError {
    /// The home is not reached now. The request is made again after [crate::RemoteOptions::retry_after].
    Link(Arc<dyn Error + Send + Sync>),
    /// The home no longer has this generation of the file. What is here still reads.
    Gone,
    /// The home refuses the read. It is not asked again before its next listing.
    Refused(Arc<dyn Error + Send + Sync>),
    /// The home sent a listing this crate refuses. It is asked for again as after [Self::Link].
    Listing(ListingRefused),
    /// The transport said a range was read and brought another number of bytes. It is made again as after [Self::Link].
    Length { wanted: u64, got: u64 },
    /// The transport said ranges were read and brought another number of them. It is made again as after [Self::Link].
    Ranges { wanted: usize, got: usize },
    /// The transport's code panicked. The request is made again as after [Self::Link].
    Panicked,
}

impl TransportError {
    /// The home is not reached, because of `error`.
    pub fn link(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        let error: Box<dyn Error + Send + Sync> = error.into();
        Self::Link(Arc::from(error))
    }

    /// The home refuses, because of `error`.
    pub fn refused(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        let error: Box<dyn Error + Send + Sync> = error.into();
        Self::Refused(Arc::from(error))
    }

    /// Whether the same request may work later.
    pub fn passes(&self) -> bool {
        match self {
            Self::Link(_)
            | Self::Listing(_)
            | Self::Length { .. }
            | Self::Ranges { .. }
            | Self::Panicked => true,
            Self::Gone | Self::Refused(_) => false,
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(_) => write!(f, "the other machine is not reached"),
            Self::Gone => write!(f, "the other machine no longer has these bytes of the file"),
            Self::Refused(_) => write!(f, "the other machine refuses the read"),
            Self::Listing(_) => write!(f, "the other machine's list of files is refused"),
            Self::Length { wanted, got } => {
                write!(
                    f,
                    "asked for {}, the transport brought {}",
                    Bytes::new(*wanted),
                    Bytes::new(*got)
                )
            }
            Self::Ranges { wanted, got } => {
                write!(f, "asked for {wanted} ranges, the transport brought {got}")
            }
            Self::Panicked => write!(f, "the transport panicked"),
        }
    }
}

impl Error for TransportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Link(e) | Self::Refused(e) => {
                let e: &(dyn Error + 'static) = &**e;
                Some(e)
            }
            Self::Listing(e) => Some(e),
            Self::Gone | Self::Length { .. } | Self::Ranges { .. } | Self::Panicked => None,
        }
    }
}

/// The way to the files of another machine, the home, which the application implements.
///
/// The calls block and come from this crate's own threads, several at once. Each must return in bounded time: a dead
/// link is a [TransportError::Link], not a call that never ends. A call that hangs keeps its thread, and with every
/// thread kept nothing more is fetched; a reader still gets its answer, by its own deadline or at once.
pub trait Transport: Send + Sync + 'static {
    /// The files there are now.
    fn list(&self) -> Result<Listing, TransportError>;

    /// The files once they differ from the listing marked `seen`: at once if they already do, or None when nothing
    /// changed for `at_most`.
    fn changed(
        &self,
        seen: ChangeMark,
        at_most: Duration,
    ) -> Result<Option<Listing>, TransportError>;

    /// Append the bytes `range` of the file `name` at `generation` to `out`, which is empty: all of them, or an error.
    ///
    /// The range is never empty, lies below the file's final length, and is at most
    /// [crate::RemoteOptions::request_len_max] long.
    fn fetch(
        &self,
        name: &str,
        generation: &Generation,
        range: Range<u64>,
        out: &mut Vec<u8>,
    ) -> Result<(), TransportError>;

    /// The most ranges that one [Self::fetch_ranges] takes to the home in one round trip, at most [crate::RANGES_MAX].
    ///
    /// The default is 1, and [Self::fetch] then brings every range: near ones are joined, so that no more requests are
    /// made than for whole blocks. An application says more once the home it talks to understands such a request. It is
    /// asked before each request, so the answer may change with the link.
    fn ranges_max(&self) -> usize {
        1
    }

    /// Push the bytes of each of `ranges` of the file `name` at `generation` to `out`, which is empty, in their order: all
    /// of them, or an error.
    ///
    /// The ranges are such that [crate::check_ranges] takes them, which the home should call before it reads, and at most
    /// [Self::ranges_max]. Their number and the length of each are checked here before a byte is kept.
    fn fetch_ranges(
        &self,
        name: &str,
        generation: &Generation,
        ranges: &[Range<u64>],
        out: &mut Vec<Vec<u8>>,
    ) -> Result<(), TransportError> {
        for range in ranges {
            let mut bytes = Vec::new();
            self.fetch(name, generation, range.clone(), &mut bytes)?;
            out.push(bytes);
        }
        Ok(())
    }
}

/// The bytes `range` of a file, checked to be as many as asked for: a short answer is never taken for the rest.
pub(crate) fn fetch(
    transport: &dyn Transport,
    name: &str,
    generation: &Generation,
    range: Range<u64>,
) -> Result<Vec<u8>, TransportError> {
    let wanted = range.end.saturating_sub(range.start);
    let mut out = Vec::with_capacity(crate::blocks::narrow(wanted));
    guarded(|| transport.fetch(name, generation, range, &mut out))?;
    let got = wide(out.len());
    if got != wanted {
        return Err(TransportError::Length { wanted, got });
    }
    Ok(out)
}

/// The bytes of each of `ranges` of a file, checked to be as many ranges as asked for, each as long.
pub(crate) fn fetch_ranges(
    transport: &dyn Transport,
    name: &str,
    generation: &Generation,
    ranges: &[Range<u64>],
) -> Result<Vec<Vec<u8>>, TransportError> {
    if let [range] = ranges {
        return fetch(transport, name, generation, range.clone()).map(|bytes| vec![bytes]);
    }
    let mut out = Vec::with_capacity(ranges.len());
    guarded(|| transport.fetch_ranges(name, generation, ranges, &mut out))?;
    if out.len() != ranges.len() {
        return Err(TransportError::Ranges {
            wanted: ranges.len(),
            got: out.len(),
        });
    }
    for (range, bytes) in ranges.iter().zip(&out) {
        let (wanted, got) = (range.end.saturating_sub(range.start), wide(bytes.len()));
        if got != wanted {
            return Err(TransportError::Length { wanted, got });
        }
    }
    Ok(out)
}

/// The ranges `transport` takes in one request now, within the limits.
pub(crate) fn ranges_max(transport: &dyn Transport) -> usize {
    guarded(|| Ok(transport.ranges_max()))
        .unwrap_or(1)
        .clamp(1, crate::serve::RANGES_MAX)
}

/// What the transport's code `call` gives; a panic in it is an error of the transport, so its waiters are told.
pub(crate) fn guarded<T>(
    call: impl FnOnce() -> Result<T, TransportError>,
) -> Result<T, TransportError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call))
        .unwrap_or(Err(TransportError::Panicked))
}
