//! [State]: what is asked for, what is here and what the home last said, under one lock.
//!
//! Everything in here is memory work. No call of it touches the disk or the transport, so a caller that takes the lock
//! never waits for either.

mod ranges;

use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Instant;

use crate::blocks::{BLOCK, Part, len_in, wide};
use crate::cache::list::ReadHere;
use crate::folder::{FileStatus, News, OpenFile, RemoteStats, Standing};
use crate::pieces::Pieces;
use crate::transport::{Generation, ListedFile, Listing, TransportError};

pub(crate) use ranges::Came;
pub use ranges::HELD_RANGES_LEN_MAX;
use ranges::RangeWant;

/// The most blocks held in memory because the cache doesn't keep them, 32 MiB: those of a file another process keeps,
/// or of a cache with no room. The blocks a waiting reader is about to take come on top.
pub const HELD_BLOCKS_MAX: usize = 128;

/// Blocks of a growth asked for at once.
const GROWTH_WINDOW: u64 = 32;

/// The number of an open file, never used twice.
pub(crate) type FileNo = u64;
/// A block of an open file.
type Key = (FileNo, u64);

/// What the disk is known to hold of a block.
#[derive(Copy, Clone, Debug)]
enum Known {
    /// Nothing, and only this process would change that.
    Absent,
    /// This many bytes from the block's start, checked against their hash.
    Here(u64),
}

/// A block asked for.
struct Want {
    /// The bytes needed, from the block's start.
    need: u64,
    /// The views that asked and still want it.
    views: BTreeSet<u64>,
    /// A growth waits for it.
    growth: bool,
    /// The number of the ask: the newest one of a view, else the first.
    asked: u64,
    /// A request for it is under way.
    taken: bool,
}

/// A block in memory.
struct InMemory {
    bytes: Arc<Vec<u8>>,
    /// The cache has it too: it goes with its last waiting reader.
    kept: bool,
}

/// New bytes at the home on their way here, before the file shows its new length.
struct Growth {
    to: u64,
    closed: bool,
    /// The next block to ask for.
    next: u64,
    missing: BTreeSet<u64>,
}

/// An open file.
struct FileState {
    name: String,
    generation: Generation,
    open: Weak<OpenFile>,
    status: FileStatus,
    /// The final length at the home, at least the one shown.
    home_len: u64,
    home_closed: bool,
    known: BTreeMap<u64, Known>,
    /// The exact ranges here.
    pieces: Pieces,
    /// The records of ranges before this one were taken in.
    records_read: u64,
    growth: Option<Growth>,
    /// The home will not give this file's bytes: asked again only after its next listing.
    stopped: Option<TransportError>,
}

struct Down {
    error: TransportError,
    until: Instant,
}

/// Where a reader finds a block's bytes.
pub(crate) enum Place {
    Memory(Arc<Vec<u8>>),
    /// In the cache, checked before.
    Disk,
    /// Perhaps in the cache: to be loaded and checked.
    Unknown,
    /// Not here.
    Missing,
}

/// What to fetch of one file.
pub(crate) enum Job {
    Blocks(BlocksJob),
    /// Exact ranges, in order, in one request.
    Ranges {
        file: Arc<OpenFile>,
        ranges: Vec<core::ops::Range<u64>>,
    },
}

/// Blocks of one file to fetch.
pub(crate) struct BlocksJob {
    pub(crate) file: Arc<OpenFile>,
    pub(crate) blocks: core::ops::Range<u64>,
    /// The final length at the home when the job was taken.
    pub(crate) home_len: u64,
}

pub(crate) struct State {
    files: BTreeMap<FileNo, FileState>,
    wants: BTreeMap<Key, Want>,
    /// The exact ranges asked for, by their start.
    range_wants: BTreeMap<(FileNo, u64), RangeWant>,
    /// The waiting readers of each block.
    waiting: BTreeMap<Key, usize>,
    memory: BTreeMap<Key, InMemory>,
    /// The blocks in memory that nobody waits for and the cache lacks, the oldest first.
    spare: VecDeque<Key>,
    /// The exact ranges in memory alone, the oldest first, and their bytes together.
    spare_ranges: VecDeque<(FileNo, core::ops::Range<u64>)>,
    spare_ranges_len: u64,
    pub(crate) listing: Arc<Listing>,
    /// The home has not listed its files yet, for this reason: `listing` is the one kept in the cache.
    unlisted: Option<TransportError>,
    /// The files whose end is in the cache, as they were shown.
    read_here: ReadHere,
    /// The list kept in the cache is older than `listing` or `read_here`.
    list_changed: bool,
    down: Option<Down>,
    numbers: u64,
    /// Grows with everything a waiting reader may wait for.
    pub(crate) arrivals: u64,
    pub(crate) stats: RemoteStats,
    /// News not told yet.
    pub(crate) news: Vec<News>,
    /// The last handle is gone: the threads end.
    pub(crate) stop: bool,
    #[cfg(feature = "test-support")]
    pub(crate) before_ask: Option<crate::folder::BeforeAsk>,
}

impl State {
    /// The home listed its files as `listing`.
    pub(crate) fn new(listing: Listing) -> Self {
        Self {
            files: BTreeMap::new(),
            wants: BTreeMap::new(),
            range_wants: BTreeMap::new(),
            waiting: BTreeMap::new(),
            memory: BTreeMap::new(),
            spare: VecDeque::new(),
            spare_ranges: VecDeque::new(),
            spare_ranges_len: 0,
            listing: Arc::new(listing),
            unlisted: None,
            read_here: ReadHere::new(),
            list_changed: true,
            down: None,
            numbers: 0,
            arrivals: 0,
            stats: RemoteStats::default(),
            news: Vec::new(),
            stop: false,
            #[cfg(feature = "test-support")]
            before_ask: None,
        }
    }

    /// The home is not reached because of `error`, and `listing` is what the cache kept.
    pub(crate) fn unlisted(listing: Listing, error: TransportError, until: Instant) -> Self {
        Self {
            unlisted: Some(error.clone()),
            down: Some(Down { error, until }),
            ..Self::new(listing)
        }
    }

    /// Why the home has not listed its files since the folder was opened; None once it has.
    pub(crate) fn why_unlisted(&self) -> Option<&TransportError> {
        self.unlisted.as_ref()
    }

    /// Whether the list of files is to be kept anew.
    pub(crate) fn list_waits(&self) -> bool {
        self.list_changed && self.unlisted.is_none()
    }

    /// The list of files to keep, when it changed since it was last taken.
    pub(crate) fn take_list(&mut self) -> Option<(Arc<Listing>, ReadHere)> {
        if !self.list_waits() {
            return None;
        }
        self.list_changed = false;
        Some((self.listing.clone(), self.read_here.clone()))
    }

    /// Note file `no` as it is shown, when its last bytes are in the cache: a tape is opened from its end, so this is
    /// how it opens while the home is not reached.
    fn note_end(&mut self, no: FileNo) {
        let Some(file) = self.files.get(&no) else {
            return;
        };
        let FileStatus {
            len,
            closed,
            standing,
        } = file.status;
        let block = len.saturating_sub(1) / BLOCK;
        let here = match file.known.get(&block) {
            Some(Known::Here(there)) => *there >= len_in(block, len),
            _ => false,
        };
        if !here || standing != Standing::Current {
            return;
        }
        let read = ListedFile {
            name: file.name.clone(),
            generation: file.generation.clone(),
            len,
            closed,
        };
        if self.read_here.get(&file.name) != Some(&read) {
            self.read_here.insert(file.name.clone(), read);
            self.list_changed = true;
        }
    }

    /// A number not given before.
    pub(crate) fn number(&mut self) -> u64 {
        self.numbers = self.numbers.saturating_add(1);
        self.numbers
    }

    fn arrived_something(&mut self) {
        self.arrivals = self.arrivals.wrapping_add(1);
    }

    // open files

    /// The open file of this name and generation.
    pub(crate) fn open_file(&self, name: &str, generation: &Generation) -> Option<Arc<OpenFile>> {
        self.files
            .values()
            .filter(|f| f.name == name && f.generation == *generation)
            .find_map(|f| f.open.upgrade())
    }

    /// Take in `open`, a file listed with the length `len`, or give the one another thread opened meanwhile.
    pub(crate) fn add(&mut self, open: &Arc<OpenFile>, len: u64, closed: bool) -> Arc<OpenFile> {
        if let Some(there) = self.open_file(&open.name, &open.generation) {
            return there;
        }
        self.files.insert(
            open.no,
            FileState {
                name: open.name.clone(),
                generation: open.generation.clone(),
                open: Arc::downgrade(open),
                status: FileStatus {
                    len,
                    closed,
                    standing: Standing::Current,
                },
                home_len: len,
                home_closed: closed,
                known: BTreeMap::new(),
                pieces: Pieces::default(),
                records_read: 0,
                growth: None,
                stopped: None,
            },
        );
        // a listing may have come since the file was looked up
        let listing = self.listing.clone();
        self.compare(open.no, &listing);
        open.clone()
    }

    /// The last handle of file `no` is gone. Says whether the home has other bytes under its name, or none.
    pub(crate) fn close(&mut self, no: FileNo) -> bool {
        self.wants.retain(|k, _| k.0 != no);
        self.waiting.retain(|k, _| k.0 != no);
        self.memory.retain(|k, _| k.0 != no);
        self.spare.retain(|k| k.0 != no);
        self.close_ranges(no);
        self.files
            .remove(&no)
            .is_some_and(|f| f.status.standing != Standing::Current)
    }

    pub(crate) fn status(&self, no: FileNo) -> Option<FileStatus> {
        self.files.get(&no).map(|f| f.status)
    }

    // what is here

    /// Where the first `need` bytes of a block are. `sole` says that only this process puts blocks in the cache.
    pub(crate) fn place(&self, no: FileNo, block: u64, need: u64, sole: bool) -> Place {
        match self.in_memory(no, block, need) {
            Some(bytes) => Place::Memory(bytes.clone()),
            None => self.on_disk(no, block, need, sole),
        }
    }

    /// The bytes in memory of a block, when they are its first `need` ones.
    pub(crate) fn in_memory(&self, no: FileNo, block: u64, need: u64) -> Option<&Arc<Vec<u8>>> {
        let bytes = &self.memory.get(&(no, block))?.bytes;
        (wide(bytes.len()) >= need).then_some(bytes)
    }

    /// Whether the disk has the first `need` bytes of a block, whatever the memory has: never [Place::Memory].
    pub(crate) fn on_disk(&self, no: FileNo, block: u64, need: u64, sole: bool) -> Place {
        match self.files.get(&no).and_then(|f| f.known.get(&block)) {
            Some(Known::Here(len)) if *len >= need => Place::Disk,
            Some(_) if sole => Place::Missing,
            _ => Place::Unknown,
        }
    }

    /// Whether the first `need` bytes of a block are known to be here.
    fn has(&self, key: Key, need: u64) -> bool {
        matches!(
            self.place(key.0, key.1, need, true),
            Place::Memory(_) | Place::Disk
        )
    }

    /// The bytes in memory of a block, when they are more than the disk is known to hold.
    pub(crate) fn longer_in_memory(&self, no: FileNo, block: u64) -> Option<Arc<Vec<u8>>> {
        let m = self.memory.get(&(no, block))?;
        let on_disk = match self.files.get(&no)?.known.get(&block) {
            Some(Known::Here(len)) => *len,
            _ => 0,
        };
        (wide(m.bytes.len()) > on_disk).then(|| m.bytes.clone())
    }

    /// The disk holds the first `len` bytes of a block, checked.
    pub(crate) fn set_here(&mut self, no: FileNo, block: u64, len: u64) {
        if let Some(file) = self.files.get_mut(&no) {
            let known = file.known.entry(block).or_insert(Known::Here(len));
            // a reader that loaded the block before it grew comes late: the longer length stands
            if !matches!(known, Known::Here(there) if *there > len) {
                *known = Known::Here(len);
            }
        }
        self.note_end(no);
    }

    /// A reader found nothing on the disk. What a request learned meanwhile stands.
    pub(crate) fn set_absent(&mut self, no: FileNo, block: u64) {
        if let Some(file) = self.files.get_mut(&no) {
            file.known.entry(block).or_insert(Known::Absent);
        }
    }

    /// What was known of a block's bytes on the disk is no longer so.
    pub(crate) fn forget(&mut self, no: FileNo, block: u64) {
        if let Some(file) = self.files.get_mut(&no) {
            file.known.remove(&block);
        }
    }

    /// Nothing checked before on the disk counts any more: the file was cut.
    pub(crate) fn forget_all(&mut self, no: FileNo) {
        if let Some(file) = self.files.get_mut(&no) {
            file.known.clear();
            file.pieces.uncheck();
        }
    }

    // asking

    /// Those of `parts` whose bytes are not listed as here, neither their block nor exact ranges.
    fn lacking<'a>(&self, no: FileNo, parts: &'a [Part]) -> Vec<&'a Part> {
        let pieces = self.files.get(&no).map(|f| &f.pieces);
        let is_listed = |p: &Part| {
            self.has((no, p.block), wide(p.within.end))
                || pieces.is_some_and(|pieces| pieces.gaps(p.bytes()).is_empty())
        };
        parts.iter().filter(|p| !is_listed(p)).collect()
    }

    /// Ask for the blocks of `missing`, which the caller just looked for, and of `ahead`, but for what is listed as
    /// here or comes as exact ranges. True when any of `missing` is listed: it came since the look, and nothing is
    /// asked for it. When all are, `ahead` is not asked for either.
    pub(crate) fn ask_parts(
        &mut self,
        no: FileNo,
        missing: &[Part],
        ahead: &[Part],
        view: Option<u64>,
    ) -> Result<bool, TransportError> {
        let mut lacking = self.lacking(no, missing);
        let some_came = lacking.len() < missing.len();
        if lacking.is_empty() {
            return Ok(some_came);
        }
        lacking.extend(self.lacking(no, ahead));
        let blocks: Vec<(u64, u64)> = lacking
            .into_iter()
            .filter(|p| !self.is_coming(no, p.bytes(), view))
            .map(|p| (p.block, wide(p.within.end)))
            .collect();
        self.ask(no, &blocks, view)?;
        Ok(some_came)
    }

    /// Ask for blocks, each with the bytes needed from its start; the error is the home's when it gives none.
    fn ask(
        &mut self,
        no: FileNo,
        blocks: &[(u64, u64)],
        view: Option<u64>,
    ) -> Result<(), TransportError> {
        if let Some(error) = self.files.get(&no).and_then(|f| f.stopped.as_ref()) {
            return Err(error.clone());
        }
        let asked = self.number();
        for &(block, need) in blocks {
            if let Some(want) = self.want((no, block), need, asked)
                && let Some(view) = view
            {
                want.views.insert(view);
                want.asked = asked;
            }
        }
        Ok(())
    }

    /// The want of a block, made when there is none; None when its bytes are here.
    fn want(&mut self, key: Key, need: u64, asked: u64) -> Option<&mut Want> {
        if self.has(key, need) {
            return None;
        }
        let want = self.wants.entry(key).or_insert(Want {
            need,
            views: BTreeSet::new(),
            growth: false,
            asked,
            taken: false,
        });
        want.need = want.need.max(need);
        Some(want)
    }

    /// Drop the wants nobody has any more. One under way ends by itself, and its bytes are kept.
    fn drop_unwanted(&mut self) {
        let waiting = &self.waiting;
        self.wants
            .retain(|k, w| w.taken || w.growth || !w.views.is_empty() || waiting.contains_key(k));
        self.drop_unwanted_ranges();
    }

    /// The view `view` wants nothing it asked for before.
    pub(crate) fn drop_view(&mut self, view: u64) {
        for want in self.wants.values_mut() {
            want.views.remove(&view);
        }
        self.drop_ranges_of(view);
        self.drop_unwanted();
    }

    /// A reader starts to wait for `blocks`: they stay in memory until it has taken them.
    pub(crate) fn start_waiting(&mut self, no: FileNo, blocks: &[u64]) {
        for &block in blocks {
            let readers = self.waiting.entry((no, block)).or_insert(0);
            *readers = readers.saturating_add(1);
            self.spare.retain(|k| *k != (no, block));
        }
    }

    /// The reader has its blocks, or gave up.
    pub(crate) fn end_waiting(&mut self, no: FileNo, blocks: &[u64]) {
        for &block in blocks {
            let key = (no, block);
            let left = self
                .waiting
                .get(&key)
                .map_or(0, |readers| readers.saturating_sub(1));
            if left > 0 {
                self.waiting.insert(key, left);
                continue;
            }
            self.waiting.remove(&key);
            match self.memory.get(&key) {
                Some(m) if m.kept => {
                    self.memory.remove(&key);
                }
                Some(_) => self.set_spare(key),
                None => {}
            }
        }
        self.drop_unwanted();
    }

    /// A block in memory only, which nobody waits for: the newest of those, of which the oldest go.
    fn set_spare(&mut self, key: Key) {
        self.spare.retain(|k| *k != key);
        self.spare.push_back(key);
        while self.spare.len() > HELD_BLOCKS_MAX {
            if let Some(oldest) = self.spare.pop_front() {
                self.memory.remove(&oldest);
            }
        }
    }

    // fetching

    /// How long the workers leave the transport alone; None when they may ask it.
    pub(crate) fn pause(&self, now: Instant) -> Option<Duration> {
        let left = self.down.as_ref()?.until.saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }

    /// The bytes that reads and views wait for, each once: counted from what is wanted now, so nothing is left over from a
    /// request that failed, was repeated or came for nobody.
    pub(crate) fn awaited(&self) -> u64 {
        let blocks = self
            .wants
            .keys()
            .map(|key| self.awaited_of_block(*key))
            .fold(0, u64::saturating_add);
        blocks.saturating_add(self.awaited_ranges())
    }

    /// The bytes of a block that a read or a view waits for: a request brings all that the home has of it.
    fn awaited_of_block(&self, key: Key) -> u64 {
        let wanted = self.wants.get(&key);
        let waited = wanted.is_some_and(|w| !w.views.is_empty() || self.waiting.contains_key(&key));
        match self.files.get(&key.0) {
            Some(file) if waited => len_in(key.1, file.home_len),
            _ => 0,
        }
    }

    /// The next blocks to fetch, at most `blocks_max` neighbours: what a view shows now first, the newest ask before
    /// the older ones; then what readers wait for, in the order they asked; then growth. Or exact ranges, at most
    /// `ranges_max`, when a view asked for them last.
    pub(crate) fn take_job(&mut self, blocks_max: u64, ranges_max: usize) -> Option<Job> {
        loop {
            let block = self
                .wants
                .iter()
                .filter(|(_, w)| !w.taken)
                .map(|(key, w)| (self.rank(key, w), *key))
                .min();
            let range = self.first_range();
            if let Some((rank, key)) = range
                && block.is_none_or(|(before, _)| rank < before)
            {
                let len_max = blocks_max.saturating_mul(BLOCK);
                match self.take_ranges(key, ranges_max, len_max) {
                    Some(job) => return Some(job),
                    None => continue,
                }
            }
            let (_, (no, first)) = block?;
            let file = self.files.get(&no);
            let Some((file, home_len)) = file.and_then(|f| Some((f.open.upgrade()?, f.home_len)))
            else {
                // the file is being closed: nobody is left to want them
                self.wants.retain(|k, _| k.0 != no);
                continue;
            };
            let mut end = first;
            while end.saturating_sub(first) < blocks_max
                && let Some(want) = self.wants.get_mut(&(no, end)).filter(|w| !w.taken)
            {
                want.taken = true;
                end = end.saturating_add(1);
            }
            return Some(Job::Blocks(BlocksJob {
                file,
                blocks: first..end,
                home_len,
            }));
        }
    }

    fn rank(&self, key: &Key, want: &Want) -> (u8, u64) {
        if !want.views.is_empty() {
            (0, u64::MAX.saturating_sub(want.asked))
        } else if self.waiting.contains_key(key) {
            (1, want.asked)
        } else {
            (2, want.asked)
        }
    }

    /// A block's first bytes came: `kept` says they are in the cache as well.
    pub(crate) fn arrived(&mut self, no: FileNo, block: u64, bytes: &[u8], kept: bool) {
        let key = (no, block);
        let len = wide(bytes.len());
        if !self.files.contains_key(&no) {
            return;
        }
        if kept {
            self.set_here(no, block, len);
        }
        let waited = self.waiting.contains_key(&key);
        if waited || !kept {
            let bytes = Arc::new(bytes.to_vec());
            self.memory.insert(key, InMemory { bytes, kept });
            if !waited {
                self.set_spare(key);
            }
        } else {
            // the cache has these bytes: shorter ones in memory are of no use
            self.memory.remove(&key);
            self.spare.retain(|k| *k != key);
        }
        if let Some(want) = self.wants.get_mut(&key) {
            // the file may have grown at the home since the request was made
            if len < want.need {
                want.taken = false;
            } else {
                self.wants.remove(&key);
                if let Some(growth) = self.files.get_mut(&no).and_then(|f| f.growth.as_mut()) {
                    growth.missing.remove(&block);
                }
            }
        }
        if let Some(name) = self.files.get(&no).map(|f| f.name.clone()) {
            self.news.push(News::Arrived(name));
        }
        self.arrived_something();
        self.drop_unwanted();
        self.grow(no);
    }

    /// A request for `blocks` brought nothing.
    pub(crate) fn blocks_failed(
        &mut self,
        no: FileNo,
        blocks: core::ops::Range<u64>,
        error: TransportError,
        until: Instant,
    ) {
        for block in blocks {
            if let Some(want) = self.wants.get_mut(&(no, block)) {
                want.taken = false;
            }
        }
        self.failed(no, error, until);
    }

    /// A request for the exact `ranges` brought nothing.
    pub(crate) fn job_ranges_failed(
        &mut self,
        no: FileNo,
        ranges: &[core::ops::Range<u64>],
        error: TransportError,
        until: Instant,
    ) {
        self.ranges_failed(no, ranges);
        self.failed(no, error, until);
    }

    /// A request for bytes of file `no` failed with `error`.
    fn failed(&mut self, no: FileNo, error: TransportError, until: Instant) {
        if error.passes() {
            self.link_down(error, until);
        } else {
            self.wants.retain(|k, _| k.0 != no);
            self.drop_ranges_of_file(no);
            if let Some(file) = self.files.get_mut(&no) {
                file.stopped = Some(error);
                file.growth = None;
                self.news.push(News::Changed(file.name.clone()));
            }
            self.arrived_something();
        }
        self.drop_unwanted();
    }

    /// The transport brought `len` bytes in one request, of `ranges` exact ranges or of blocks.
    pub(crate) fn answered(&mut self, len: u64, ranges: u64) {
        self.link_up();
        let stats = &mut self.stats;
        stats.requests = stats.requests.saturating_add(1);
        stats.ranges = stats.ranges.saturating_add(ranges);
        stats.fetched = exact_units::Bytes::new(stats.fetched.get().saturating_add(len));
    }

    // the home

    /// Why the home is not reached.
    pub(crate) fn link_error(&self) -> Option<TransportError> {
        self.down.as_ref().map(|d| d.error.clone())
    }

    /// The home is not reached: it is asked again from `until` on.
    pub(crate) fn link_down(&mut self, error: TransportError, until: Instant) {
        if self.down.is_none() {
            self.news.push(News::LinkLost);
        }
        self.down = Some(Down { error, until });
    }

    /// The home answered.
    pub(crate) fn link_up(&mut self) {
        if self.down.take().is_some() {
            self.news.push(News::LinkBack);
        }
    }

    /// The home's files are now those of `listing`, which was checked.
    pub(crate) fn listed(&mut self, listing: Listing) {
        self.link_up();
        self.unlisted = None;
        self.list_changed = true;
        self.listing = Arc::new(listing);
        self.news.push(News::Listed);
        let listing = self.listing.clone();
        self.read_here
            .retain(|name, _| listing.file(name).is_some());
        let open: Vec<FileNo> = self.files.keys().copied().collect();
        for no in open {
            self.compare(no, &listing);
        }
        self.arrived_something();
    }

    /// Compare open file `no` with what the home lists.
    fn compare(&mut self, no: FileNo, listing: &Listing) {
        let Some(file) = self.files.get_mut(&no) else {
            return;
        };
        let standing = match listing.file(&file.name) {
            None => Standing::Removed,
            Some(l) if l.generation != file.generation => Standing::Replaced,
            Some(l) => {
                file.stopped = None;
                // a byte once final stays so: a home that says less has not looked yet
                if l.len >= file.home_len {
                    file.home_len = l.len;
                    file.home_closed |= l.closed;
                }
                Standing::Current
            }
        };
        if file.status.standing != standing {
            file.status.standing = standing;
            self.news.push(News::Changed(file.name.clone()));
        }
        self.grow(no);
    }

    /// Bring the new bytes of file `no` here, a window at a time, then show its new length.
    fn grow(&mut self, no: FileNo) {
        loop {
            let Some(file) = self.files.get_mut(&no) else {
                return;
            };
            if file.stopped.is_some() {
                return;
            }
            if file.growth.is_none() {
                if file.home_len <= file.status.len && file.home_closed == file.status.closed {
                    return;
                }
                file.growth = Some(Growth {
                    to: file.home_len,
                    closed: file.home_closed,
                    next: file.status.len / BLOCK,
                    missing: BTreeSet::new(),
                });
            }
            let Some(growth) = file.growth.as_mut() else {
                return;
            };
            if !growth.missing.is_empty() {
                return;
            }
            let (to, end) = (growth.to, growth.to.div_ceil(BLOCK));
            // all new bytes are here, or only the close is new
            if growth.next >= end || to == file.status.len {
                file.status.len = to;
                file.status.closed = growth.closed;
                file.growth = None;
                self.news.push(News::Changed(file.name.clone()));
                self.arrived_something();
                self.note_end(no);
                // the home may have gone on meanwhile
                continue;
            }
            let window = growth.next..end.min(growth.next.saturating_add(GROWTH_WINDOW));
            growth.next = window.end;
            let asked = self.number();
            let mut missing = BTreeSet::new();
            for block in window {
                if let Some(want) = self.want((no, block), len_in(block, to), asked) {
                    want.growth = true;
                    missing.insert(block);
                }
            }
            if let Some(growth) = self.files.get_mut(&no).and_then(|f| f.growth.as_mut()) {
                growth.missing = missing;
            }
        }
    }
}
