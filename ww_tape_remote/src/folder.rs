//! [RemoteFolder]: the files of one transport, and the threads that fetch them.

use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use exact_units::Bytes;

use crate::blocks::{BLOCK, Part, len_in, narrow, start_of, wide};
use crate::cache::BlockCache;
use crate::cache::entry::{Entry, Loaded, Stored};
use crate::cache::ranges::Kept;
use crate::error::RemoteError;
use crate::file::{Reading, RemoteFile};
use crate::pieces::Held;
use crate::state::{BlocksJob, Came, FileNo, Job, Place, State};
use crate::transport::{
    ChangeMark, Generation, Listing, Transport, TransportError, fetch, fetch_ranges, guarded,
    ranges_max,
};

/// What is told as it happens ([RemoteOptions::on_news]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum News {
    /// Bytes of the file named came: a [RemoteError::NotHere] of it may read now.
    Arrived(String),
    /// The [FileStatus] of the file named changed, or the home gives no more of its bytes.
    Changed(String),
    /// The home listed its files anew.
    Listed,
    /// The home is not reached any more ([RemoteFolder::link_error]).
    LinkLost,
    /// The home is reached again.
    LinkBack,
}

/// What an application does with [News].
pub type OnNews = Arc<dyn Fn(&News) + Send + Sync>;

/// How a [RemoteFolder] reads.
#[derive(Clone)]
pub struct RemoteOptions {
    /// Whose files these are, such as a machine and a project: the same name in another scope is another file in the
    /// cache.
    pub scope: String,
    /// The most requests to the transport at once, each on a thread of its own.
    pub in_flight_max: NonZeroUsize,
    /// The most bytes of one request: neighbouring blocks up to this length are fetched in one. At least one block.
    pub request_len_max: Bytes<u64>,
    /// How long the transport is left alone after it failed.
    pub retry_after: Duration,
    /// How long one [Transport::changed] is asked to wait.
    pub watch_for: Duration,
    /// Told of what comes, on the thread that brought it, with no lock held. It must return at once and not panic:
    /// it asks for a new frame, say.
    pub on_news: Option<OnNews>,
}

impl Default for RemoteOptions {
    /// 8 requests of up to 1 MiB, a second between tries, changes waited for 30 s at a time.
    fn default() -> Self {
        Self {
            scope: String::new(),
            in_flight_max: NonZeroUsize::new(8).unwrap_or(NonZeroUsize::MIN),
            request_len_max: Bytes::new(1 << 20),
            retry_after: Duration::from_secs(1),
            watch_for: Duration::from_secs(30),
            on_news: None,
        }
    }
}

/// Whether a file's name still stands for the bytes opened.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Current,
    /// The home has another generation under the name: open the name again to read it. What is here of this one
    /// still reads.
    Replaced,
    /// The home lists no file of the name.
    Removed,
}

/// What a reader of a file sees of it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FileStatus {
    /// The file's length: final at the home, and the bytes that came after the open were brought here first.
    pub len: u64,
    /// Whether the file is closed: it grows no more.
    pub closed: bool,
    pub standing: Standing,
}

/// What a folder did since it was opened, and what it still waits for.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteStats {
    /// Bytes the transport brought.
    pub fetched: Bytes<u64>,
    /// Requests the transport answered with bytes.
    pub requests: u64,
    /// Exact ranges in those requests ([RemoteFile::ask_ranges]).
    pub ranges: u64,
    /// Blocks of the cache that did not match their hash and were taken as not there.
    pub damaged: u64,
    /// Blocks and exact ranges fetched that the cache didn't keep: no room, a disk that refused, or a file another process keeps.
    pub not_kept: u64,
    /// Bytes asked for that have not come yet, for all reads that wait and all views, each byte once.
    ///
    /// This is what is asked for at this moment, not all that is left: a reader asks for more once these are here. The new
    /// bytes of a growing file, which no read asked for, are not in it.
    pub awaited: Bytes<u64>,
}

/// An open file, shared by its handles.
pub(crate) struct OpenFile {
    pub(crate) no: FileNo,
    pub(crate) name: String,
    pub(crate) generation: Generation,
    entry: Entry,
    pub(crate) shared: Arc<Shared>,
}

impl OpenFile {
    /// The cache's file of its blocks.
    #[cfg(any(unix, windows))]
    pub(crate) fn blocks(&self) -> &std::fs::File {
        self.entry.blocks()
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        let no = self.no;
        if self.shared.with(|s| s.close(no)) {
            self.entry.set_replaced();
        }
    }
}

/// What the handles and the threads share.
pub(crate) struct Shared {
    transport: Box<dyn Transport>,
    cache: BlockCache,
    options: RemoteOptions,
    state: Mutex<State>,
    /// Something to fetch, or the end.
    work: Condvar,
    /// Something a reader may wait for, or the end.
    arrived: Condvar,
}

/// What a test does between a look and the ask after it.
#[cfg(feature = "test-support")]
pub(crate) type BeforeAsk = Arc<dyn Fn() + Send + Sync>;

/// Ends the threads with the last handle. They are not waited for: a transport that hangs would hold the drop.
pub(crate) struct Threads(Arc<Shared>);

impl Drop for Threads {
    fn drop(&mut self) {
        self.0.with(|s| s.stop = true);
        self.0.keep_list();
    }
}

/// The files of another machine, read through a [Transport] and a [BlockCache].
///
/// It runs [RemoteOptions::in_flight_max] threads that fetch and one that waits for changes. They end once the
/// folder and every [RemoteFile] and [View] of it are dropped.
#[derive(Clone)]
pub struct RemoteFolder {
    shared: Arc<Shared>,
    threads: Arc<Threads>,
}

impl RemoteFolder {
    /// Ask the home for its files and start to read them. It waits for the home's first answer.
    ///
    /// When the home is not reached, the folder opens with the files the cache last kept a list of, or with none, and
    /// goes on asking: [Self::link_error] says why, and [News::Listed] comes with the home's first listing. What was
    /// read before still reads. Such a file has the length up to which it was read, which grows as usual once the home
    /// is back.
    pub fn open(
        transport: impl Transport,
        cache: &BlockCache,
        options: RemoteOptions,
    ) -> Result<Self, RemoteError> {
        let retry_after = options.retry_after;
        let state = match checked(guarded(|| transport.list())) {
            Ok(listing) => State::new(listing),
            // the home answered, and will not or can't give a list
            Err(error) if !error.passes() || matches!(error, TransportError::Listing(_)) => {
                return Err(error.into());
            }
            Err(error) => {
                let kept = cache.kept_listing(&options.scope)?;
                State::unlisted(kept.unwrap_or_default(), error, next_try(retry_after))
            }
        };
        let workers = options.in_flight_max.get();
        let shared = Arc::new(Shared {
            transport: Box::new(transport),
            cache: cache.clone(),
            options,
            state: Mutex::new(state),
            work: Condvar::new(),
            arrived: Condvar::new(),
        });
        // made first: a thread that can't be started ends those before it
        let threads = Arc::new(Threads(shared.clone()));
        for _ in 0..workers {
            start("ww_tape_fetch", &shared, Shared::work)?;
        }
        start("ww_tape_watch", &shared, Shared::watch)?;
        Ok(Self { shared, threads })
    }

    /// The home's files as it last listed them, also before this folder was opened ([Self::open]).
    pub fn listing(&self) -> Arc<Listing> {
        self.shared.lock().listing.clone()
    }

    /// The home's files once they differ from the listing marked `seen`, or as they are after `at_most`.
    pub fn wait_listing(&self, seen: ChangeMark, at_most: Duration) -> Arc<Listing> {
        self.shared
            .wait_while(at_most, |s| s.listing.mark == seen)
            .listing
            .clone()
    }

    /// The file `name` as the home has it now, read as `reading` says.
    ///
    /// It opens the file's place in the cache and fetches nothing. While the home has not listed its files yet, a name
    /// the cache knows nothing of is a [RemoteError::Transport] with the reason, not a [RemoteError::NotListed].
    ///
    /// # Panics
    ///
    /// When `reading` holds a [View] of another folder.
    pub fn file(&self, name: &str, reading: Reading) -> Result<RemoteFile, RemoteError> {
        let listing = self.listing();
        let listed = listing.file(name).ok_or_else(|| self.not_listed(name))?;
        let shared = &self.shared;
        let there = shared.with(|s| s.open_file(name, &listed.generation));
        let open = if let Some(open) = there {
            open
        } else {
            let scope = &shared.options.scope;
            let fresh = Arc::new(OpenFile {
                no: shared.with(State::number),
                name: name.to_owned(),
                generation: listed.generation.clone(),
                entry: shared.cache.entry(scope, name, &listed.generation)?,
                shared: shared.clone(),
            });
            let open = shared.with(|s| s.add(&fresh, listed.len, listed.closed));
            shared.read_records(&open);
            open
        };
        Ok(RemoteFile::new(open, self.threads.clone(), reading))
    }

    fn not_listed(&self, name: &str) -> RemoteError {
        match self.shared.lock().why_unlisted() {
            Some(error) => RemoteError::Transport(error.clone()),
            None => RemoteError::NotListed(name.to_owned()),
        }
    }

    /// A new view: who asks in [Reading::Present].
    pub fn view(&self) -> View {
        View(Arc::new(ViewInner {
            no: self.shared.with(State::number),
            shared: self.shared.clone(),
            _threads: self.threads.clone(),
        }))
    }

    /// Why the home is not reached; None while it is.
    pub fn link_error(&self) -> Option<TransportError> {
        self.shared.lock().link_error()
    }

    /// Run `hook` whenever a read or an ask has looked for bytes, before it asks for those it did not find; None: no
    /// hook.
    ///
    /// It runs on the reader's thread with no lock held, so a test lets bytes come at that very moment.
    ///
    /// # Panics
    ///
    /// When another thread panicked while it changed the folder's state.
    #[cfg(feature = "test-support")]
    pub fn set_before_ask(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.shared.lock().before_ask = hook;
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub(crate) fn threads(&self) -> &Arc<Threads> {
        &self.threads
    }

    /// What the folder did so far, and what it still waits for.
    pub fn stats(&self) -> RemoteStats {
        let state = self.shared.lock();
        RemoteStats {
            awaited: Bytes::new(state.awaited()),
            ..state.stats
        }
    }
}

/// A part of the screen that reads without waiting, such as a lane: what it asked for is fetched while it wants it.
///
/// Its clones are the same view. Once the last is dropped, what it asked for and nobody else wants is not fetched.
#[derive(Clone)]
pub struct View(Arc<ViewInner>);

struct ViewInner {
    no: u64,
    shared: Arc<Shared>,
    _threads: Arc<Threads>,
}

impl View {
    /// The view shows something else now: requests for what it asked before are dropped, unless it asks again.
    pub fn renew(&self) {
        self.0.shared.with(|s| s.drop_view(self.0.no));
    }

    pub(crate) fn no(&self) -> u64 {
        self.0.no
    }

    pub(crate) fn is_of(&self, shared: &Arc<Shared>) -> bool {
        Arc::ptr_eq(&self.0.shared, shared)
    }
}

impl Drop for ViewInner {
    fn drop(&mut self) {
        self.shared.with(|s| s.drop_view(self.no));
    }
}

/// Start a thread that runs `run`.
fn start(name: &str, shared: &Arc<Shared>, run: fn(&Shared)) -> Result<(), RemoteError> {
    let shared = shared.clone();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || run(&shared))
        .map(drop)
        .map_err(RemoteError::Threads)
}

/// A listing within the caps.
fn checked(listing: Result<Listing, TransportError>) -> Result<Listing, TransportError> {
    let listing = listing?;
    listing.check().map_err(TransportError::Listing)?;
    Ok(listing)
}

/// When a transport may be asked again after a failure now.
fn next_try(retry_after: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(retry_after).unwrap_or(now)
}

/// What a fetching thread does next.
enum Work {
    Fetch(Job),
    /// Keep the list of files, which changed.
    KeepList,
}

/// Bytes of an exact range that are here.
enum Stretch<'a> {
    /// Read already; `on_disk` says that they lie in the cache's file too.
    Bytes { bytes: &'a [u8], on_disk: bool },
    /// In the cache's file at these places, checked before.
    Disk(Range<u64>),
}

impl Stretch<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Bytes { bytes, .. } => bytes.len(),
            Self::Disk(range) => narrow(range.end.saturating_sub(range.start)),
        }
    }
}

/// Neighbouring blocks fetched in one request.
struct Request {
    blocks: Range<u64>,
    /// The first block's bytes that are here already.
    head: Vec<u8>,
    /// How many of those the cache holds.
    on_disk: usize,
}

impl Shared {
    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means a thread panicked while it changed the state: the folder stops"
    )]
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("a remote folder's lock poisoned by a panic")
    }

    /// Change the state, wake whoever waits for a change, and tell the news once the lock is given back.
    pub(crate) fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.lock();
        let out = change(&mut state);
        let news = core::mem::take(&mut state.news);
        drop(state);
        self.work.notify_all();
        self.arrived.notify_all();
        if let Some(tell) = &self.options.on_news {
            for n in &news {
                tell(n);
            }
        }
        out
    }

    /// Wait on `arrived` while `same` holds, `at_most` this long.
    #[expect(clippy::expect_used, reason = "as in lock")]
    fn wait_while(
        &self,
        at_most: Duration,
        mut same: impl FnMut(&State) -> bool,
    ) -> MutexGuard<'_, State> {
        self.arrived
            .wait_timeout_while(self.lock(), at_most, |s| !s.stop && same(s))
            .expect("a remote folder's lock poisoned by a panic")
            .0
    }

    /// The status of `file` once it differs from `seen`, or as it is after `at_most`.
    pub(crate) fn wait_status(
        &self,
        no: FileNo,
        seen: &FileStatus,
        at_most: Duration,
    ) -> Option<FileStatus> {
        self.wait_while(at_most, |s| s.status(no).as_ref() == Some(seen))
            .status(no)
    }

    /// Wait until something came after `seen`; false when `at_most` passed first.
    pub(crate) fn wait_arrival(&self, seen: u64, at_most: Duration) -> bool {
        self.wait_while(at_most, |s| s.arrivals == seen).arrivals != seen
    }

    /// A number that grows with everything a reader may wait for.
    pub(crate) fn arrivals(&self) -> u64 {
        self.lock().arrivals
    }

    /// [Self::arrivals] once it is no longer `seen`, or as it is after `at_most` or once `ended` is set, with the
    /// lock taken after that ([Self::with]).
    pub(crate) fn wait_arrival_or(&self, seen: u64, at_most: Duration, ended: &AtomicBool) -> u64 {
        self.wait_while(at_most, |s| {
            s.arrivals == seen && !ended.load(Ordering::Relaxed)
        })
        .arrivals
    }

    /// The most bytes of one request for blocks or ranges.
    pub(crate) fn request_len_max(&self) -> u64 {
        self.options.request_len_max.get().max(BLOCK)
    }

    /// The moment between a look for bytes and the ask for those not found.
    #[cfg(feature = "test-support")]
    pub(crate) fn before_ask(&self) {
        let hook = self.lock().before_ask.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    // reading what is here

    /// Take in the exact ranges the cache keeps of `file` that were not taken in before.
    fn read_records(&self, file: &OpenFile) {
        let from = self.lock().records_read(file.no);
        let (kept, next) = file.entry.kept_ranges(from);
        if next > from {
            self.lock().add_kept(file.no, kept, next);
        }
    }

    /// Give each stretch of the bytes `range` that lies in one exact range to `take`, with where it starts in `range` and
    /// whether it lies in the cache's file; false when any byte is in none, or its range is found damaged. `take` says
    /// whether it could be read: a range that could not is forgotten, so what is listed as here after a look that failed
    /// came later.
    fn in_ranges(
        &self,
        file: &OpenFile,
        range: Range<u64>,
        mut take: impl FnMut(usize, &Stretch<'_>) -> bool,
    ) -> bool {
        // before the look, as in copy
        let cuts = file.entry.cuts();
        let mut at = range.start;
        let mut read_anew = !file.entry.is_writer();
        while at < range.end {
            let Some(piece) = self.lock().piece_at(file.no, at) else {
                // the process that keeps the file may have kept more since
                if core::mem::take(&mut read_anew) {
                    self.read_records(file);
                    continue;
                }
                return false;
            };
            let end = piece.range.end.min(range.end);
            let to = narrow(at.saturating_sub(range.start));
            let within = narrow(at.saturating_sub(piece.range.start))
                ..narrow(end.saturating_sub(piece.range.start));
            let taken = match piece.held {
                Held::Memory(bytes) => bytes.get(within).is_some_and(|bytes| {
                    take(
                        to,
                        &Stretch::Bytes {
                            bytes,
                            on_disk: false,
                        },
                    )
                }),
                Held::Disk {
                    checked: true,
                    record,
                } => {
                    let read = take(to, &Stretch::Disk(at..end));
                    if !read {
                        let range = piece.range;
                        self.lock().forget_piece(file.no, &Kept { record, range });
                    }
                    read
                }
                Held::Disk { record, .. } => {
                    let kept = Kept {
                        record,
                        range: piece.range,
                    };
                    self.load_range(file, &kept, cuts).is_some_and(|bytes| {
                        let bytes = bytes.get(within);
                        bytes.is_some_and(|bytes| {
                            take(
                                to,
                                &Stretch::Bytes {
                                    bytes,
                                    on_disk: true,
                                },
                            )
                        })
                    })
                }
            };
            if !taken {
                return false;
            }
            at = end;
        }
        file.entry.cuts() == cuts
    }

    /// The bytes the cache has of `kept`, checked, and that noted as [Self::load] notes it. Damaged ones are forgotten.
    fn load_range(&self, file: &OpenFile, kept: &Kept, cuts: u64) -> Option<Vec<u8>> {
        let loaded = file.entry.load_range(kept);
        let mut state = self.lock();
        match loaded {
            Loaded::Here(bytes) => {
                if file.entry.is_writer() && file.entry.cuts() == cuts {
                    state.set_piece_checked(file.no, &kept.range);
                }
                return Some(bytes);
            }
            Loaded::Damaged => state.stats.damaged = state.stats.damaged.saturating_add(1),
            Loaded::Absent => {}
        }
        state.forget_piece(file.no, kept);
        drop(state);
        file.entry.drop_range(kept);
        None
    }

    /// Copy `part` of `file` into `buf`, whose range it names; false when its bytes are not here. It reads the
    /// memory and the disk, never the transport.
    pub(crate) fn copy(&self, file: &OpenFile, part: &Part, buf: &mut [u8]) -> bool {
        self.copy_of_block(file, part, buf) || self.copy_of_ranges(file, part, buf)
    }

    /// [Self::copy] from the exact ranges here.
    fn copy_of_ranges(&self, file: &OpenFile, part: &Part, buf: &mut [u8]) -> bool {
        let Some(to) = buf.get_mut(part.at.clone()) else {
            return false;
        };
        self.in_ranges(file, part.bytes(), |at, stretch| {
            let Some(to) = to.get_mut(at..at.saturating_add(stretch.len())) else {
                return false;
            };
            match stretch {
                Stretch::Bytes { bytes, .. } => to.copy_from_slice(bytes),
                Stretch::Disk(range) => return file.entry.read(range.start, to),
            }
            true
        })
    }

    /// [Self::copy] from the block here.
    fn copy_of_block(&self, file: &OpenFile, part: &Part, buf: &mut [u8]) -> bool {
        let Some(to) = buf.get_mut(part.at.clone()) else {
            return false;
        };
        let from = |bytes: &[u8], to: &mut [u8]| match bytes.get(part.within.clone()) {
            Some(bytes) => {
                to.copy_from_slice(bytes);
                true
            }
            None => false,
        };
        let need = wide(part.within.end);
        // before the look: a cut taken in after it may put a hole where the look says a block is
        let cuts = file.entry.cuts();
        let place = self
            .lock()
            .place(file.no, part.block, need, file.entry.is_writer());
        match place {
            Place::Memory(bytes) => from(&bytes, to),
            Place::Disk => {
                let offset = start_of(part.block).saturating_add(wide(part.within.start));
                let read = file.entry.read(offset, to);
                if !read {
                    self.lock().forget(file.no, part.block);
                }
                read && file.entry.cuts() == cuts
            }
            Place::Unknown => self
                .load(file, part.block)
                .is_some_and(|bytes| from(&bytes, to)),
            Place::Missing => false,
        }
    }

    /// Whether the bytes of `part` lie in the cache's file of `file`, checked; false when they are here in memory
    /// alone, None when they are not here.
    #[cfg(any(unix, windows))]
    pub(crate) fn is_on_disk(&self, file: &OpenFile, part: &Part) -> Option<bool> {
        let need = wide(part.within.end);
        // as in copy: a cut taken in after this may put a hole where the look says a block is
        let cuts = file.entry.cuts();
        let sole = file.entry.is_writer();
        let (place, in_memory) = {
            let state = self.lock();
            (
                state.on_disk(file.no, part.block, need, sole),
                state.in_memory(file.no, part.block, need).is_some(),
            )
        };
        let on_disk = match place {
            Place::Disk => true,
            Place::Unknown => self
                .load(file, part.block)
                .is_some_and(|bytes| wide(bytes.len()) >= need),
            Place::Memory(_) | Place::Missing => false,
        };
        if on_disk && file.entry.cuts() == cuts {
            return Some(true);
        }
        if in_memory {
            return Some(false);
        }
        let mut on_disk = true;
        let here = self.in_ranges(file, part.bytes(), |_, stretch| {
            on_disk &= !matches!(stretch, Stretch::Bytes { on_disk: false, .. });
            true
        });
        here.then_some(on_disk)
    }

    /// Make the cache's file of `file` at least `len` long, for a mapping of that length.
    #[cfg(any(unix, windows))]
    pub(crate) fn reserve(&self, file: &OpenFile, len: u64) -> Result<(), RemoteError> {
        while let Stored::Cut(reached) = file.entry.extend(len)? {
            self.start_over(file, reached);
        }
        Ok(())
    }

    /// Take in that `file` was cut, as [Stored::Cut] says.
    fn start_over(&self, file: &OpenFile, reached: u64) {
        self.with(|s| {
            s.forget_all(file.no);
            file.entry.start_over(reached);
        });
    }

    /// Whether the bytes of `part` are here: a block the cache may have is checked against its hash.
    pub(crate) fn is_here(&self, file: &OpenFile, part: &Part) -> bool {
        let need = wide(part.within.end);
        let place = self
            .lock()
            .place(file.no, part.block, need, file.entry.is_writer());
        let in_block = match place {
            Place::Memory(_) | Place::Disk => true,
            Place::Unknown => self
                .load(file, part.block)
                .is_some_and(|bytes| wide(bytes.len()) >= need),
            Place::Missing => false,
        };
        in_block || self.in_ranges(file, part.bytes(), |_, _| true)
    }

    /// The bytes the cache has of a block, checked, and that noted.
    ///
    /// It is noted only of a file this process keeps. Another process may write to the others, over a cut it didn't
    /// see here, so their blocks are checked at every read.
    fn load(&self, file: &OpenFile, block: u64) -> Option<Vec<u8>> {
        let sole = file.entry.is_writer();
        let cuts = file.entry.cuts();
        let loaded = file.entry.load(block);
        let mut state = self.lock();
        match loaded {
            Loaded::Here(bytes) => {
                if sole && file.entry.cuts() == cuts {
                    state.set_here(file.no, block, wide(bytes.len()));
                }
                let list_waits = state.list_waits();
                drop(state);
                if list_waits {
                    self.work.notify_all();
                }
                return Some(bytes);
            }
            Loaded::Damaged => {
                state.stats.damaged = state.stats.damaged.saturating_add(1);
            }
            Loaded::Absent => {}
        }
        // a file another process keeps may have the block the next time
        if sole {
            state.set_absent(file.no, block);
        }
        None
    }

    // fetching

    /// A fetching thread.
    fn work(&self) {
        while let Some(work) = self.next_work() {
            match work {
                Work::Fetch(Job::Blocks(job)) => self.fetch_job(&job),
                Work::Fetch(Job::Ranges { file, ranges }) => self.fetch_ranges(&file, &ranges),
                Work::KeepList => self.keep_list(),
            }
        }
    }

    /// Keep the list of files in the cache, when it changed. A disk that refuses costs only an open while the home is
    /// not reached, and the next change tries again.
    fn keep_list(&self) {
        let newest = || self.lock().take_list();
        self.cache.keep_listing(&self.options.scope, newest).ok();
    }

    /// What to do next, waited for; None at the end.
    fn next_work(&self) -> Option<Work> {
        let blocks_max = self.request_len_max() / BLOCK;
        loop {
            // the application's own code, asked with no lock held. The link may be another one each time round.
            let ranges_max = ranges_max(&*self.transport);
            let mut state = self.lock();
            if state.stop {
                return None;
            }
            if state.list_waits() {
                return Some(Work::KeepList);
            }
            let pause = state.pause(Instant::now());
            if pause.is_none()
                && let Some(job) = state.take_job(blocks_max, ranges_max)
            {
                return Some(Work::Fetch(job));
            }
            #[expect(clippy::expect_used, reason = "as in lock")]
            let woken = match pause {
                Some(pause) => self
                    .work
                    .wait_timeout(state, pause)
                    .map(|(state, _)| state)
                    .expect("a remote folder's lock poisoned by a panic"),
                None => self
                    .work
                    .wait(state)
                    .expect("a remote folder's lock poisoned by a panic"),
            };
            drop(woken);
        }
    }

    /// Fetch the blocks of `job` that are not here, keep them, and hand them to whoever waits.
    fn fetch_job(&self, job: &BlocksJob) {
        for request in self.requests(job) {
            let first = start_of(request.blocks.start);
            let last = request.blocks.end.saturating_sub(1);
            let range = first.saturating_add(wide(request.head.len()))
                ..start_of(last).saturating_add(len_in(last, job.home_len));
            let file = &job.file;
            match fetch(&*self.transport, &file.name, &file.generation, range) {
                Ok(bytes) => {
                    self.with(|s| s.answered(wide(bytes.len()), 0));
                    self.keep(file, request, &bytes);
                }
                Err(error) => {
                    let until = next_try(self.options.retry_after);
                    self.with(|s| s.blocks_failed(file.no, request.blocks, error, until));
                }
            }
        }
    }

    /// Fetch exact ranges in one request, keep them, and hand them to whoever waits.
    fn fetch_ranges(&self, file: &OpenFile, ranges: &[Range<u64>]) {
        let answer = fetch_ranges(&*self.transport, &file.name, &file.generation, ranges);
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                let until = next_try(self.options.retry_after);
                self.with(|s| s.job_ranges_failed(file.no, ranges, error, until));
                return;
            }
        };
        let len = answer
            .iter()
            .fold(0_u64, |n, bytes| n.saturating_add(wide(bytes.len())));
        self.with(|s| s.answered(len, wide(ranges.len())));
        let cuts = file.entry.cuts();
        let starts = ranges.iter().map(|r| r.start);
        let pairs: Vec<(u64, &[u8])> = starts
            .clone()
            .zip(answer.iter().map(Vec::as_slice))
            .collect();
        let (stored, records) = file.entry.store_ranges(&pairs);
        if let Stored::Cut(reached) = stored {
            self.start_over(file, reached);
        }
        self.with(|s| {
            let kept = stored == Stored::Kept && file.entry.cuts() == cuts;
            if !kept {
                s.stats.not_kept = s.stats.not_kept.saturating_add(wide(ranges.len()));
            }
            let records = records.into_iter().map(Some).filter(|_| kept);
            let records = records.chain(core::iter::repeat(None));
            let came = starts.zip(answer).zip(records);
            let came = came.map(|((start, bytes), record)| Came {
                start,
                bytes,
                record,
            });
            s.ranges_came(file.no, came.collect());
        });
    }

    /// The requests that bring what lacks of `job`'s blocks. A block that is whole here already is handed on, and one
    /// of which the first bytes are here starts a request of its own, for the rest.
    fn requests(&self, job: &BlocksJob) -> Vec<Request> {
        let mut requests: Vec<Request> = Vec::new();
        for block in job.blocks.clone() {
            let (head, on_disk) = self.head(&job.file, block);
            if wide(head.len()) >= len_in(block, job.home_len) {
                let kept = on_disk == head.len();
                self.with(|s| s.arrived(job.file.no, block, &head, kept));
                continue;
            }
            match requests.last_mut() {
                Some(r) if head.is_empty() && r.blocks.end == block => {
                    r.blocks.end = block.saturating_add(1);
                }
                _ => requests.push(Request {
                    blocks: block..block.saturating_add(1),
                    head,
                    on_disk,
                }),
            }
        }
        requests
    }

    /// The bytes here of a block, from its start, and how many of them the cache holds.
    fn head(&self, file: &OpenFile, block: u64) -> (Vec<u8>, usize) {
        let (memory, place) = {
            let state = self.lock();
            let place = state.place(file.no, block, 1, file.entry.is_writer());
            (state.longer_in_memory(file.no, block), place)
        };
        if let Some(bytes) = memory {
            return (bytes.to_vec(), 0);
        }
        if matches!(place, Place::Missing) {
            return (Vec::new(), 0);
        }
        // read and checked again, also when it was before: the new hash covers these bytes too
        self.lock().forget(file.no, block);
        let head = self.load(file, block).unwrap_or_default();
        let on_disk = head.len();
        (head, on_disk)
    }

    /// Put the bytes a request brought into the cache, block by block, and hand each on.
    fn keep(&self, file: &OpenFile, request: Request, bytes: &[u8]) {
        let mut all = request.head;
        all.extend_from_slice(bytes);
        let mut on_disk = request.on_disk;
        for (block, bytes) in request.blocks.zip(all.chunks(narrow(BLOCK))) {
            let cuts = file.entry.cuts();
            let stored = file.entry.store(block, on_disk, bytes);
            on_disk = 0;
            if let Stored::Cut(reached) = stored {
                self.start_over(file, reached);
            }
            self.with(|s| {
                let kept = stored == Stored::Kept && file.entry.cuts() == cuts;
                if !kept {
                    s.stats.not_kept = s.stats.not_kept.saturating_add(1);
                }
                s.arrived(file.no, block, bytes, kept);
            });
        }
    }

    // the home

    /// The thread that hears of changes.
    fn watch(&self) {
        let mut anew = self.lock().why_unlisted().is_some();
        loop {
            let (stop, seen) = {
                let state = self.lock();
                (state.stop, state.listing.mark)
            };
            if stop {
                return;
            }
            // after a failure the whole list: what was missed meanwhile is in it
            let listing = if anew {
                checked(guarded(|| self.transport.list())).map(Some)
            } else {
                guarded(|| self.transport.changed(seen, self.options.watch_for))
                    .and_then(|listing| listing.map(|l| checked(Ok(l))).transpose())
            };
            anew = listing.is_err();
            match listing {
                Ok(Some(listing)) => self.with(|s| s.listed(listing)),
                Ok(None) => self.with(State::link_up),
                Err(error) => {
                    let until = next_try(self.options.retry_after);
                    self.with(|s| s.link_down(error, until));
                    drop(self.wait_while(self.options.retry_after, |_| true));
                }
            }
        }
    }
}
