//! [RemoteFile]: a file of another machine as a [ByteSource].

use core::ops::Range;
use core::time::Duration;
use std::sync::Arc;
use std::time::Instant;

use ww_tape::ByteSource;

use crate::blocks::{BLOCK, Part, narrow, parts, start_of, wide};
use crate::error::RemoteError;
use crate::folder::{FileStatus, OpenFile, Shared, Threads, View};
use crate::transport::{Generation, TransportError};

/// Blocks a waiting read asks for and holds in memory at once, 8 MiB: a longer read goes on in steps, and a follower
/// asks for no more ahead.
const WAIT_WINDOW: usize = 32;
/// How long a wait without an end sleeps at a time.
const LONG_WAIT: Duration = Duration::from_secs(3600);

/// What a read does when bytes are not here.
#[derive(Clone)]
pub enum Reading {
    /// It fetches them and waits, at most this long for each read, then gives [RemoteError::Late]. For an opening, a
    /// player or a decoder, on a thread that may wait. While the home is not reached it goes on trying.
    Wait(Duration),
    /// It gives [RemoteError::NotHere] at once and asks for them in the background, for this view. It reads the
    /// memory and this machine's disk and never waits for the transport. For a thread that draws.
    Present(View),
}

impl Reading {
    /// # Panics
    ///
    /// When it holds a view of a folder other than `shared`'s.
    pub(crate) fn check_folder(&self, shared: &Arc<Shared>) {
        if let Self::Present(view) = self {
            assert!(
                view.is_of(shared),
                "a view reads files of the folder that made it"
            );
        }
    }
}

/// A file of a [RemoteFolder](crate::RemoteFolder), at the generation it had when it was opened.
///
/// Its clones share what is here, and each may read in its own way ([Self::reading]).
#[derive(Clone)]
pub struct RemoteFile {
    open: Arc<OpenFile>,
    threads: Arc<Threads>,
    reading: Reading,
}

impl RemoteFile {
    pub(crate) fn new(open: Arc<OpenFile>, threads: Arc<Threads>, reading: Reading) -> Self {
        reading.check_folder(&open.shared);
        Self {
            open,
            threads,
            reading,
        }
    }

    /// The same file, read as `reading` says.
    ///
    /// # Panics
    ///
    /// When `reading` holds a [View] of another folder.
    pub fn reading(&self, reading: Reading) -> Self {
        Self::new(self.open.clone(), self.threads.clone(), reading)
    }

    /// The name the home lists the file by.
    pub fn name(&self) -> &str {
        &self.open.name
    }

    /// Which bytes of that name these are.
    pub fn generation(&self) -> &Generation {
        &self.open.generation
    }

    /// The file's length and whether it is closed, replaced or removed. It never waits.
    ///
    /// The length grows only once the new bytes are here, so a refresh right after reads them without waiting, as
    /// long as the cache or the memory still holds them.
    ///
    /// # Panics
    ///
    /// When another thread panicked while it changed the folder's state, as every call then does.
    #[expect(
        clippy::expect_used,
        reason = "a file is in the state from its open to the drop of its last handle, and this is one"
    )]
    pub fn status(&self) -> FileStatus {
        let status = self.shared().lock().status(self.open.no);
        status.expect("an open file has a status")
    }

    /// The status once it differs from `seen`, or as it is after `at_most`: how a follower waits for growth.
    pub fn wait_status(&self, seen: &FileStatus, at_most: Duration) -> FileStatus {
        self.shared()
            .wait_status(self.open.no, seen, at_most)
            .unwrap_or_else(|| self.status())
    }

    /// Whether the bytes `range` are here; those that aren't are asked for in the background, for `view`. It never
    /// waits for the transport. A player reads ahead this way.
    ///
    /// # Panics
    ///
    /// When `view` is one of another folder.
    pub fn ask(&self, view: &View, range: Range<u64>) -> Result<bool, RemoteError> {
        assert!(
            view.is_of(&self.open.shared),
            "a view asks for files of the folder that made it"
        );
        self.check_end(range.end)?;
        let missing = self.ask_missing(
            parts(range),
            |p| self.shared().is_here(&self.open, p),
            |missing| self.ask_for(missing, &[], Some(view)),
        )?;
        Ok(missing.is_empty())
    }

    /// Ask for exactly the bytes `ranges` in the background, for `view`, and say whether all are here. It never waits for the
    /// transport.
    ///
    /// For places that lie apart and that the caller knows, such as from an index: the bytes between them are not fetched,
    /// and many ranges go in one request where the transport takes them ([crate::Transport::ranges_max]). A read of them that
    /// follows waits for them, or says that they are not here, and asks for no block. A file read in order is asked for with
    /// [Self::ask].
    ///
    /// # Panics
    ///
    /// When `view` is one of another folder.
    pub fn ask_ranges(&self, view: &View, ranges: &[Range<u64>]) -> Result<bool, RemoteError> {
        assert!(
            view.is_of(&self.open.shared),
            "a view asks for files of the folder that made it"
        );
        for range in ranges {
            self.check_end(range.end)?;
        }
        let (no, len_max) = (self.open.no, self.shared().request_len_max());
        let missing = self.ask_missing(
            ranges.iter().cloned().flat_map(parts),
            |p| self.shared().is_here(&self.open, p),
            |missing| {
                #[cfg(feature = "test-support")]
                self.shared().before_ask();
                self.shared()
                    .with(|s| s.ask_ranges(no, missing, view.no(), len_max))
            },
        )?;
        Ok(missing.is_empty())
    }

    /// Whether the bytes `range` are here, in memory or in this machine's cache. It asks for nothing and never waits for the
    /// transport; false past the length shown. For a reader that takes a coarser answer where they aren't.
    pub fn is_here(&self, range: Range<u64>) -> bool {
        self.check_end(range.end).is_ok()
            && parts(range).all(|part| self.shared().is_here(&self.open, &part))
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.open.shared
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn open_file(&self) -> &Arc<OpenFile> {
        &self.open
    }

    /// Refuse a read that ends past the length shown.
    fn check_end(&self, end: u64) -> Result<(), RemoteError> {
        let len = self.status().len;
        if end > len {
            return Err(RemoteError::PastEnd { end, len });
        }
        Ok(())
    }

    /// Look with `is_here` for each of `parts`, `ask` for those that are not here, and give them.
    ///
    /// `ask` says whether any of them came since the look. Those are looked for again at once: nothing was asked for
    /// them, so no news of them would come. This ends, because a look that can't read what is listed as here takes it
    /// off the list: only bytes that came after that look are looked for once more.
    fn ask_missing(
        &self,
        parts: impl Iterator<Item = Part>,
        mut is_here: impl FnMut(&Part) -> bool,
        ask: impl Fn(&[Part]) -> Result<bool, TransportError>,
    ) -> Result<Vec<Part>, RemoteError> {
        let mut missing: Vec<Part> = parts.filter(|p| !is_here(p)).collect();
        while !missing.is_empty() && ask(&missing)? {
            missing.retain(|p| !is_here(p));
        }
        Ok(missing)
    }

    /// Ask for the blocks of `missing`, which a look did not find, and for those of `ahead`, and say whether any of
    /// `missing` came since that look.
    fn ask_for(
        &self,
        missing: &[Part],
        ahead: &[Part],
        view: Option<&View>,
    ) -> Result<bool, TransportError> {
        #[cfg(feature = "test-support")]
        self.shared().before_ask();
        let (no, view) = (self.open.no, view.map(View::no));
        self.shared()
            .with(|s| s.ask_parts(no, missing, ahead, view))
    }

    /// Read from `offset` into `buf`, at most to the end of its block and of the file, and say how many bytes. When
    /// they are not here, the blocks after them are asked for too.
    pub(crate) fn read_ahead(&self, offset: u64, buf: &mut [u8]) -> Result<usize, RemoteError> {
        let len = self.status().len;
        let block = offset / BLOCK;
        let block_end = start_of(block.saturating_add(1)).min(len);
        let end = offset.saturating_add(wide(buf.len())).min(block_end);
        let n = narrow(end.saturating_sub(offset));
        let Some(buf) = buf.get_mut(..n).filter(|buf| !buf.is_empty()) else {
            return Ok(0);
        };
        let window_end = start_of(block.saturating_add(wide(WAIT_WINDOW))).min(len);
        let ahead: Vec<Part> = parts(block_end..window_end).collect();
        self.take(offset..end, &ahead, |p| {
            self.shared().copy(&self.open, p, buf)
        })?;
        Ok(n)
    }

    /// See that the bytes `range` are here, as this handle reads: true when all lie in the cache's file.
    #[cfg(any(unix, windows))]
    pub(crate) fn bring_to_disk(&self, range: Range<u64>) -> Result<bool, RemoteError> {
        self.check_end(range.end)?;
        let mut all_on_disk = true;
        self.take(range, &[], |p| {
            let on_disk = self.shared().is_on_disk(&self.open, p);
            all_on_disk &= on_disk != Some(false);
            on_disk.is_some()
        })?;
        Ok(all_on_disk)
    }

    /// Give each part of `range` to `take`, which says whether its bytes are here, and get those that are not, as
    /// this handle reads. When any is not here, the blocks `ahead` are asked for too.
    fn take(
        &self,
        range: Range<u64>,
        ahead: &[Part],
        mut take: impl FnMut(&Part) -> bool,
    ) -> Result<(), RemoteError> {
        match &self.reading {
            Reading::Present(view) => {
                let missing = self.ask_missing(parts(range), take, |missing| {
                    self.ask_for(missing, ahead, Some(view))
                })?;
                if missing.is_empty() {
                    return Ok(());
                }
                Err(RemoteError::NotHere {
                    range: span(&missing),
                })
            }
            Reading::Wait(at_most) => {
                let deadline = Instant::now().checked_add(*at_most);
                let all: Vec<Part> = parts(range).collect();
                for window in all.chunks(WAIT_WINDOW) {
                    self.wait_for(deadline, window, ahead, &mut take)?;
                }
                Ok(())
            }
        }
    }

    /// Give each part of `window` to `take` once it is here, until `deadline`; None: no end.
    fn wait_for(
        &self,
        deadline: Option<Instant>,
        window: &[Part],
        ahead: &[Part],
        take: &mut impl FnMut(&Part) -> bool,
    ) -> Result<(), RemoteError> {
        let shared = self.shared();
        let mut left = window.to_vec();
        left.retain(|p| !take(p));
        if left.is_empty() {
            return Ok(());
        }
        let _waiting = Waiting::start(&self.open, &[left.as_slice(), ahead].concat());
        loop {
            // taken before the look: what comes after it ends the wait below
            let seen = shared.lock().arrivals;
            left.retain(|p| !take(p));
            if left.is_empty() {
                return Ok(());
            }
            if self.ask_for(&left, ahead, None)? {
                // came since the look: taken at once, as in ask_missing
                continue;
            }
            let at_most =
                deadline.map_or(LONG_WAIT, |d| d.saturating_duration_since(Instant::now()));
            if !shared.wait_arrival(seen, at_most) && deadline.is_some() {
                return Err(RemoteError::Late {
                    range: span(&left),
                    link: shared.lock().link_error(),
                });
            }
        }
    }
}

/// From the first byte that `missing` lacks to the last.
fn span(missing: &[Part]) -> Range<u64> {
    let start = missing.first().map_or(0, |p| {
        start_of(p.block).saturating_add(wide(p.within.start))
    });
    let end = missing.last().map_or(start, |p| {
        start_of(p.block).saturating_add(wide(p.within.end))
    });
    start..end
}

/// The blocks a reader waits for: they stay in memory from their arrival until it has them.
struct Waiting<'a> {
    open: &'a OpenFile,
    blocks: Vec<u64>,
}

impl<'a> Waiting<'a> {
    fn start(open: &'a OpenFile, parts: &[Part]) -> Self {
        let blocks: Vec<u64> = parts.iter().map(|p| p.block).collect();
        open.shared.with(|s| s.start_waiting(open.no, &blocks));
        Self { open, blocks }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.open
            .shared
            .with(|s| s.end_waiting(self.open.no, &self.blocks));
    }
}

impl ByteSource for RemoteFile {
    type Error = RemoteError;

    /// The length shown ([RemoteFile::status]).
    fn size(&self) -> Result<u64, RemoteError> {
        Ok(self.status().len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), RemoteError> {
        let end = offset.saturating_add(wide(buf.len()));
        self.check_end(end)?;
        self.take(offset..end, &[], |p| self.shared().copy(&self.open, p, buf))
    }
}
