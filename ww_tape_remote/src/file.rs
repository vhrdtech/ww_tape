//! [RemoteFile]: a file of another machine as a [ByteSource].

use core::ops::Range;
use core::time::Duration;
use std::sync::Arc;
use std::time::Instant;

use ww_tape::ByteSource;

use crate::blocks::{Part, parts, start_of, wide};
use crate::error::RemoteError;
use crate::folder::{FileStatus, OpenFile, Shared, Threads, View};
use crate::transport::Generation;

/// Blocks a waiting read asks for and holds in memory at once, 8 MiB: a longer read goes on in steps.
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
        if let Reading::Present(view) = &reading {
            assert!(
                view.is_of(&open.shared),
                "a view reads files of the folder that made it"
            );
        }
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
        let missing: Vec<Part> = parts(range)
            .filter(|p| !self.shared().is_here(&self.open, p))
            .collect();
        self.ask_for(&missing, Some(view))?;
        Ok(missing.is_empty())
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.open.shared
    }

    /// Refuse a read that ends past the length shown.
    fn check_end(&self, end: u64) -> Result<(), RemoteError> {
        let len = self.status().len;
        if end > len {
            return Err(RemoteError::PastEnd { end, len });
        }
        Ok(())
    }

    fn ask_for(&self, missing: &[Part], view: Option<&View>) -> Result<(), RemoteError> {
        if missing.is_empty() {
            return Ok(());
        }
        let blocks: Vec<(u64, u64)> = missing
            .iter()
            .map(|p| (p.block, wide(p.within.end)))
            .collect();
        let no = self.open.no;
        self.shared()
            .with(|s| s.ask(no, &blocks, view.map(View::no)))?;
        Ok(())
    }

    /// Read what is here, and ask for the rest for `view`.
    fn read_present(
        &self,
        view: &View,
        range: Range<u64>,
        buf: &mut [u8],
    ) -> Result<(), RemoteError> {
        let missing: Vec<Part> = parts(range)
            .filter(|p| !self.shared().copy(&self.open, p, buf))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        self.ask_for(&missing, Some(view))?;
        Err(RemoteError::NotHere {
            range: span(&missing),
        })
    }

    /// Read `range`, fetching what is not here, until `deadline`; None: no end.
    fn read_waiting(
        &self,
        deadline: Option<Instant>,
        range: Range<u64>,
        buf: &mut [u8],
    ) -> Result<(), RemoteError> {
        let all: Vec<Part> = parts(range).collect();
        for window in all.chunks(WAIT_WINDOW) {
            self.wait_for(deadline, window, buf)?;
        }
        Ok(())
    }

    fn wait_for(
        &self,
        deadline: Option<Instant>,
        window: &[Part],
        buf: &mut [u8],
    ) -> Result<(), RemoteError> {
        let shared = self.shared();
        let mut left = window.to_vec();
        left.retain(|p| !shared.copy(&self.open, p, buf));
        if left.is_empty() {
            return Ok(());
        }
        let _waiting = Waiting::start(&self.open, &left);
        loop {
            // taken before the look: what comes after it ends the wait below
            let seen = shared.lock().arrivals;
            left.retain(|p| !shared.copy(&self.open, p, buf));
            if left.is_empty() {
                return Ok(());
            }
            self.ask_for(&left, None)?;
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
        match &self.reading {
            Reading::Present(view) => self.read_present(view, offset..end, buf),
            Reading::Wait(at_most) => {
                self.read_waiting(Instant::now().checked_add(*at_most), offset..end, buf)
            }
        }
    }
}
