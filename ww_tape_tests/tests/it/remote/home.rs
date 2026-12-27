//! A home in memory: a [Transport] whose files, answers and their order a test decides.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use ww_tape_remote::{ChangeMark, Generation, ListedFile, Listing, Transport, TransportError};

use super::{BLOCK, LONG};

/// What a fetch does instead of answering.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// The link is down.
    Link,
    Gone,
    Refused,
    /// It says it is done, one byte short.
    Short,
    /// It brings a byte too many.
    Long,
    Panic,
}

struct File {
    generation: u64,
    bytes: Arc<Vec<u8>>,
    /// Up to where the bytes are final.
    len: usize,
    closed: bool,
}

#[derive(Default)]
struct State {
    files: BTreeMap<String, File>,
    /// The listing given instead of one of `files`.
    listing: Option<Listing>,
    mark: u64,
    /// Nothing is answered.
    down: bool,
    /// Fetches wait, but for those of the blocks in `through`.
    shut: bool,
    through: BTreeSet<u64>,
    /// What the next fetches of the byte at this offset do, and how many of them.
    faults: BTreeMap<u64, (Fault, usize)>,
    /// Every range asked for, in order.
    asked: Vec<Range<u64>>,
}

/// The home; its clones are the same one.
#[derive(Clone, Default)]
pub(super) struct Home(Arc<(Mutex<State>, Condvar)>);

impl Home {
    /// A home with one closed file.
    pub(super) fn of(name: &str, bytes: &[u8]) -> Self {
        let home = Self::default();
        home.put(name, 1, bytes);
        home
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.0.lock().unwrap()
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let out = change(&mut self.lock());
        self.0.1.notify_all();
        out
    }

    /// A change that a listing shows.
    fn change_files(&self, change: impl FnOnce(&mut State)) {
        self.change(|s| {
            change(s);
            s.mark += 1;
        });
    }

    /// The file `name` is now `bytes`, closed, at `generation`.
    pub(super) fn put(&self, name: &str, generation: u64, bytes: &[u8]) {
        self.show(name, generation, bytes, bytes.len(), true);
    }

    /// The file `name` is now `bytes`, of which the first `len` are final.
    pub(super) fn show(&self, name: &str, generation: u64, bytes: &[u8], len: usize, closed: bool) {
        let file = File {
            generation,
            bytes: Arc::new(bytes.to_vec()),
            len,
            closed,
        };
        self.change_files(|s| {
            s.files.insert(name.to_owned(), file);
        });
    }

    pub(super) fn remove(&self, name: &str) {
        self.change_files(|s| {
            s.files.remove(name);
        });
    }

    /// List `listing` instead of the files.
    pub(super) fn list_as(&self, listing: Listing) {
        self.change_files(|s| s.listing = Some(listing));
    }

    /// Say that something changed, so that the files are listed anew.
    pub(super) fn touch(&self) {
        self.change_files(|_| {});
    }

    pub(super) fn set_down(&self, down: bool) {
        self.change(|s| s.down = down);
    }

    /// The next `times` fetches of the byte at `offset` do `fault`.
    pub(super) fn fail(&self, offset: u64, fault: Fault, times: usize) {
        self.change(|s| s.faults.insert(offset, (fault, times)));
    }

    /// Fetches wait from now on.
    pub(super) fn shut(&self) {
        self.change(|s| {
            s.shut = true;
            s.through.clear();
        });
    }

    /// The fetches that start in `block` go through.
    pub(super) fn let_through(&self, block: u64) {
        self.change(|s| s.through.insert(block));
    }

    pub(super) fn open_gate(&self) {
        self.change(|s| s.shut = false);
    }

    /// Every range asked for so far, in order.
    pub(super) fn asked(&self) -> Vec<Range<u64>> {
        self.lock().asked.clone()
    }

    /// Wait until `n` ranges were asked for.
    pub(super) fn wait_asked(&self, n: usize) {
        let (state, late) = self
            .0
            .1
            .wait_timeout_while(self.lock(), LONG, |s| s.asked.len() < n)
            .unwrap();
        assert!(
            !late.timed_out(),
            "{} of {n} ranges asked for",
            state.asked.len()
        );
    }
}

fn listing_of(state: &State) -> Listing {
    let mark = ChangeMark(state.mark);
    if let Some(listing) = &state.listing {
        return Listing {
            mark,
            ..listing.clone()
        };
    }
    let files = state.files.iter().map(|(name, f)| ListedFile {
        name: name.clone(),
        generation: Generation::new(f.generation.to_le_bytes()),
        len: f.len as u64,
        closed: f.closed,
    });
    Listing {
        files: files.collect(),
        mark,
    }
}

impl Transport for Home {
    fn list(&self) -> Result<Listing, TransportError> {
        let state = self.lock();
        if state.down {
            return Err(TransportError::link("the home is down"));
        }
        Ok(listing_of(&state))
    }

    fn changed(
        &self,
        seen: ChangeMark,
        at_most: Duration,
    ) -> Result<Option<Listing>, TransportError> {
        let same = |s: &mut State| s.mark == seen.0 && !s.down;
        let (state, _) = self
            .0
            .1
            .wait_timeout_while(self.lock(), at_most, same)
            .unwrap();
        if state.down {
            return Err(TransportError::link("the home is down"));
        }
        Ok((state.mark != seen.0).then(|| listing_of(&state)))
    }

    fn fetch(
        &self,
        name: &str,
        generation: &Generation,
        range: Range<u64>,
        out: &mut Vec<u8>,
    ) -> Result<(), TransportError> {
        self.change(|s| s.asked.push(range.clone()));
        let block = range.start / BLOCK;
        let mut state = self
            .0
            .1
            .wait_while(self.lock(), |s| s.shut && !s.through.contains(&block))
            .unwrap();
        if state.down {
            return Err(TransportError::link("the home is down"));
        }
        let fault = state
            .faults
            .range_mut(range.clone())
            .find(|(_, (_, times))| *times > 0)
            .map(|(_, (fault, times))| {
                *times -= 1;
                *fault
            });
        let file = state
            .files
            .get(name)
            .filter(|f| Generation::new(f.generation.to_le_bytes()) == *generation)
            .map(|f| (f.bytes.clone(), f.len));
        drop(state);
        let Some((bytes, len)) = file else {
            return Err(TransportError::Gone);
        };
        assert!(!range.is_empty(), "an empty range is never asked for");
        assert!(range.end <= len as u64, "{range:?} of {len} final bytes");
        let bytes = &bytes[range.start as usize..range.end as usize];
        match fault {
            None => out.extend_from_slice(bytes),
            Some(Fault::Link) => {
                // what came before the link broke is never taken
                out.extend_from_slice(&bytes[..bytes.len() / 2]);
                return Err(TransportError::link("the link broke"));
            }
            Some(Fault::Gone) => return Err(TransportError::Gone),
            Some(Fault::Refused) => return Err(TransportError::refused("not for you")),
            Some(Fault::Short) => out.extend_from_slice(&bytes[..bytes.len() - 1]),
            Some(Fault::Long) => {
                out.extend_from_slice(bytes);
                out.push(0);
            }
            Some(Fault::Panic) => panic!("a fault of the test's home"),
        }
        Ok(())
    }
}
