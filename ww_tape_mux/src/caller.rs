//! Writing on the threads that call, for a mux without a thread of its own ([WriterOn::Caller](crate::WriterOn)): a
//! browser page has only the one.
//!
//! A call that waits writes units until its answer is there; [write_queued] writes what was sent and not waited for.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, TryLockError, Weak};
use std::time::Duration;

use ww_tape::PieceStore;

use crate::clock::Instant;
use crate::queue::lock;
use crate::thread::{Step, Writer};

/// How long a waiting thread leaves a writer another thread is running before it looks again.
const BUSY_RECHECK: Duration = Duration::from_millis(1);

/// What a turn of a writer did.
pub(crate) enum Turned {
    /// It placed a unit, or completed one into the queue: more may wait.
    Worked,
    /// Nothing to place before this instant, unless a unit is sent.
    Idle(Instant),
    /// The writer ended.
    Ended,
}

/// A writer the calling threads run.
pub(crate) trait Turn: Send + Sync {
    /// Place one unit, if one waits. A writer running already is left alone: on another thread, or further up this one.
    fn turn(&self) -> Turned;
}

/// A writer without a thread; None once it ended.
struct Caller<T: PieceStore>(Mutex<Option<Writer<T>>>);

impl<T> Turn for Caller<T>
where
    T: PieceStore + Send,
    T::Sink: Send,
    T::Key: Send,
    T::Error: Send + Sync,
{
    fn turn(&self) -> Turned {
        let now = Instant::now();
        let mut held = match self.0.try_lock() {
            Ok(w) => w,
            Err(TryLockError::WouldBlock) => {
                return Turned::Idle(now.checked_add(BUSY_RECHECK).unwrap_or(now));
            }
            // the writer panicked: that panic went on in the thread that ran it
            Err(TryLockError::Poisoned(_)) => return Turned::Ended,
        };
        let Some(writer) = held.as_mut() else {
            return Turned::Ended;
        };
        match writer.step(now) {
            Step::Worked => Turned::Worked,
            Step::Idle => Turned::Idle(writer.deadline()),
            Step::Ends(exit) => {
                if let Some(writer) = held.take() {
                    writer.finish(exit);
                }
                Turned::Ended
            }
        }
    }
}

// owned by this module: every writer without a thread, in the order their turns come
// spirit-level: allow(static-interior-mutability) a page has one thread: a wait on one mux must run every other's writer
static WRITERS: Mutex<VecDeque<Weak<dyn Turn>>> = Mutex::new(VecDeque::new());
// owned by this module: how many WRITERS holds, so that a wait on a mux with a thread takes no lock
static WRITERS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Have the calling threads run `writer` from now on, until it ends or what is returned is dropped.
pub(crate) fn add<T>(writer: Writer<T>) -> Arc<dyn Turn>
where
    T: PieceStore + Send + 'static,
    T::Sink: Send,
    T::Key: Send,
    T::Error: Send + Sync,
{
    let caller: Arc<dyn Turn> = Arc::new(Caller(Mutex::new(Some(writer))));
    let mut writers = lock(&WRITERS);
    writers.push_back(Arc::downgrade(&caller));
    WRITERS_COUNT.store(writers.len(), Ordering::Release);
    caller
}

/// The writer whose turn it is, put behind the others; those whose mux is gone are left out.
fn next() -> Option<Arc<dyn Turn>> {
    let mut writers = lock(&WRITERS);
    let mut found = None;
    while let Some(w) = writers.pop_front() {
        if let Some(caller) = w.upgrade() {
            writers.push_back(w);
            found = Some(caller);
            break;
        }
    }
    WRITERS_COUNT.store(writers.len(), Ordering::Release);
    found
}

/// Give the writers without a thread turns until one works. Idle until the nearest of their deadlines when none does;
/// ended when there is none.
pub(crate) fn turn_any() -> Turned {
    let mut idle: Option<Instant> = None;
    for _ in 0..WRITERS_COUNT.load(Ordering::Acquire) {
        let Some(writer) = next() else {
            break;
        };
        match writer.turn() {
            Turned::Worked => return Turned::Worked,
            Turned::Idle(until) => idle = Some(idle.map_or(until, |i| i.min(until))),
            Turned::Ended => {}
        }
    }
    idle.map_or(Turned::Ended, Turned::Idle)
}

/// Write what was sent to every mux without a thread ([WriterOn::Caller](crate::WriterOn)), for `budget` and the one
/// unit under way when it is up. Whether units may still wait.
///
/// An application calls this once per frame with the time a frame can spare. It also completes the chunks whose
/// latency is up and does the chores of [MuxOptions::tick](crate::MuxOptions::tick). A unit is a chunk or a block, so
/// the overrun is the time one of them takes. Muxes with a thread are left alone.
pub fn write_queued(budget: Duration) -> bool {
    let started = Instant::now();
    while matches!(turn_any(), Turned::Worked) {
        if started.elapsed() >= budget {
            return true;
        }
    }
    false
}

/// Run `writer` to its end; its queue is closed.
pub(crate) fn run_to_end(writer: &dyn Turn) {
    loop {
        match writer.turn() {
            Turned::Worked => {}
            // another thread runs it
            Turned::Idle(_) => std::thread::yield_now(),
            Turned::Ended => return,
        }
    }
}
