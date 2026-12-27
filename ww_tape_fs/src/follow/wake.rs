//! Waiting for a chain's files to change: inotify on Linux, else the poll interval alone.
//!
//! A thread waits in [FollowWake::wait], also one that doesn't hold the follower ([ChainFollower::wake]). A task
//! waits in [Wake::changed], a future woken by a thread of the follower's own that does the same wait: no async
//! runtime is needed, and none is blocked.
//!
//! [ChainFollower::wake]: super::ChainFollower::wake

use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(target_os = "linux")]
use rustix::fd::OwnedFd;

use super::files::{ChainFiles, ChainWake, TaskWake};

/// Wakes a thread when a file of a chain changed: a watch of the chain's directory of its own
/// ([ChainFollower::wake]).
///
/// It is `Send` and `Sync`, and borrows no follower: one thread waits in [Self::wait] while another reads with the
/// follower. A change made after the handle was made, and since its last wait returned, ends the next wait at once:
/// the watch queues it. So no change is lost between a [ChainFollower::try_next] that found nothing and the wait
/// after it. A wait may also return early, on a signal or a change the reader saw already: the reader looks again
/// and waits again.
///
/// Without inotify (another system, or a directory that can't be watched) a wait lasts its `at_most`
/// ([Self::watches]). A file system that doesn't report changes (some network file systems) wakes no wait either: a
/// reader that must see such changes waits [FollowOptions::poll](super::FollowOptions::poll) at most.
///
/// [ChainFollower::wake]: super::ChainFollower::wake
/// [ChainFollower::try_next]: super::ChainFollower::try_next
pub struct FollowWake {
    #[cfg(target_os = "linux")]
    inotify: Option<Arc<OwnedFd>>,
}

impl FollowWake {
    /// A watch of `dir` of its own; the poll alone when one can't be had.
    pub(crate) fn new(
        #[cfg_attr(
            not(target_os = "linux"),
            expect(unused_variables, reason = "only inotify watches the directory")
        )]
        dir: &Path,
    ) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            inotify: inotify(dir).map(Arc::new),
        }
    }

    /// Whether a change of the files ends a wait before its `at_most` is up (inotify), as
    /// [ChainFollower::is_woken](super::ChainFollower::is_woken).
    pub fn watches(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.inotify.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Return once a file of the chain changed after the handle was made or since the last wait returned, or
    /// `at_most` passed.
    ///
    /// Several threads waiting on one handle at once share its watch: a change ends the waits under way, and the
    /// first to return takes it from the ones still to come.
    pub fn wait(&self, at_most: Duration) {
        #[cfg(target_os = "linux")]
        if let Some(fd) = &self.inotify {
            wait_inotify(fd, None, at_most);
            return;
        }
        std::thread::sleep(at_most);
    }
}

impl ChainWake for FollowWake {
    fn watches(&self) -> bool {
        Self::watches(self)
    }

    fn wait(&self, at_most: Duration) {
        Self::wait(self, at_most);
    }

    /// A wait on the watch and on a pipe: its write end closed ends the wait.
    fn for_task(&self) -> io::Result<Option<TaskWake>> {
        #[cfg(target_os = "linux")]
        if let Some(fd) = self.inotify.clone() {
            use rustix::pipe::{PipeFlags, pipe_with};
            let (rx, tx) = pipe_with(PipeFlags::CLOEXEC)?;
            return Ok(Some(TaskWake {
                wait: Box::new(move |at_most| wait_inotify(&fd, Some(&rx), at_most)),
                end: Box::new(tx),
            }));
        }
        Ok(None)
    }
}

impl core::fmt::Debug for FollowWake {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FollowWake")
            .field("watches", &self.watches())
            .finish()
    }
}

/// Wakes a follower when a file of its chain changed, or after a poll interval at most.
pub(crate) struct Wake<W> {
    /// The watch of the files, made for the first wait ([Self::is_new]).
    watch: OnceLock<W>,
    /// The thread that waits for a task, started at the first [Self::changed].
    task: Option<TaskWait>,
}

impl<W: ChainWake> Wake<W> {
    /// A wake for changes of a chain's files, which each call names. Nothing is watched before the first wait.
    pub(crate) fn new() -> Self {
        Self {
            watch: OnceLock::new(),
            task: None,
        }
    }

    fn watch(&self, files: &impl ChainFiles<Wake = W>) -> &W {
        self.watch.get_or_init(|| files.wake())
    }

    /// Whether this call made the watch: a change since the reader last looked is not in it, so the reader looks
    /// once more before it waits.
    pub(crate) fn is_new(&self, files: &impl ChainFiles<Wake = W>) -> bool {
        let new = self.watch.get().is_none();
        self.watch(files);
        new
    }

    /// Whether a change wakes it before the interval is up.
    pub(crate) fn watches(&self, files: &impl ChainFiles<Wake = W>) -> bool {
        self.watch(files).watches()
    }

    /// Return once a file changed, or `at_most` passed.
    pub(crate) fn wait(&self, files: &impl ChainFiles<Wake = W>, at_most: Duration) {
        self.watch(files).wait(at_most);
    }

    /// [Self::wait] as a future, on the watch [Self::is_new] made: ready once a file changed, or `at_most` passed.
    /// Dropped before, it takes nothing.
    pub(crate) fn changed(&mut self, at_most: Duration) -> Changed<'_, W> {
        Changed {
            wake: self,
            at_most,
            armed: false,
        }
    }

    /// The task's waiting thread, started now when it isn't yet.
    fn task_wait(&mut self) -> io::Result<&TaskWait> {
        let task = match self.task.take() {
            Some(t) => t,
            None => {
                let watch = self.watch.get().map(ChainWake::for_task).transpose()?;
                TaskWait::start(watch.flatten())?
            }
        };
        Ok(self.task.insert(task))
    }
}

/// A task's wait for a change ([Wake::changed]).
pub(crate) struct Changed<'a, W> {
    wake: &'a mut Wake<W>,
    at_most: Duration,
    /// Whether it asked the waiting thread to wait.
    armed: bool,
}

impl<W: ChainWake> Future for Changed<'_, W> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let at_most = this.at_most;
        let task = match this.wake.task_wait() {
            Ok(t) => t,
            Err(e) => return Poll::Ready(Err(e)),
        };
        let mut s = lock(&task.shared.state);
        if this.armed && s.fired {
            s.fired = false;
            return Poll::Ready(Ok(()));
        }
        s.waker = Some(cx.waker().clone());
        if !this.armed {
            // a change the thread saw for a wait dropped before is older than this one's look at the files
            s.fired = false;
            s.at_most = at_most;
            s.armed = true;
            this.armed = true;
            drop(s);
            task.shared.ask.notify_one();
        }
        Poll::Pending
    }
}

/// What the waiting thread and the task share.
struct TaskState {
    /// The task to wake.
    waker: Option<Waker>,
    /// How long the thread waits at most.
    at_most: Duration,
    /// A task waits: the thread is to wait for a change.
    armed: bool,
    /// The thread's wait ended since the task armed it.
    fired: bool,
    /// The follower is gone: the thread ends.
    stop: bool,
}

struct TaskShared {
    state: Mutex<TaskState>,
    /// The thread waiting to be armed or stopped.
    ask: Condvar,
}

/// The thread that waits for a follower's task, and how to stop it.
struct TaskWait {
    shared: Arc<TaskShared>,
    thread: Option<JoinHandle<()>>,
    /// [TaskWake::end]: dropped, it ends the thread's wait at once.
    end: Option<Box<dyn Send + Sync>>,
}

impl TaskWait {
    /// A thread that waits with `watch`; None: it only lets the time pass.
    fn start(watch: Option<TaskWake>) -> io::Result<Self> {
        let shared = Arc::new(TaskShared {
            state: Mutex::new(TaskState {
                waker: None,
                at_most: Duration::ZERO,
                armed: false,
                fired: false,
                stop: false,
            }),
            ask: Condvar::new(),
        });
        let theirs = shared.clone();
        let (wait, end) = watch.map(|w| (w.wait, w.end)).unzip();
        let thread = std::thread::Builder::new()
            .name("ww_tape_follow".to_owned())
            .spawn(move || run(&theirs, wait))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            end,
        })
    }
}

impl Drop for TaskWait {
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.ask.notify_one();
        drop(self.end.take());
        if let Some(t) = self.thread.take() {
            // the thread's wait ends at once: stopped above. A panic in it is not raised again: a drop doesn't panic
            drop(t.join());
        }
    }
}

/// The waiting thread: each time a task arms it, wait for a change, then wake the task.
fn run(shared: &TaskShared, mut wait: Option<Box<dyn FnMut(Duration) + Send>>) {
    loop {
        let at_most = {
            let mut s = lock(&shared.state);
            while !s.armed && !s.stop {
                #[expect(clippy::expect_used, reason = "as in lock")]
                let g = shared
                    .ask
                    .wait(s)
                    .expect("a follower lock poisoned by a panic");
                s = g;
            }
            if s.stop {
                return;
            }
            s.at_most
        };
        match &mut wait {
            Some(wait) => wait(at_most),
            None => wait_stop(shared, at_most),
        }
        let mut s = lock(&shared.state);
        s.armed = false;
        s.fired = true;
        let waker = s.waker.take();
        let stop = s.stop;
        drop(s);
        waker.into_iter().for_each(Waker::wake);
        if stop {
            return;
        }
    }
}

/// Wait `at_most`, or until the follower is gone.
fn wait_stop(shared: &TaskShared, at_most: Duration) {
    let s = lock(&shared.state);
    #[expect(clippy::expect_used, reason = "as in lock")]
    drop(
        shared
            .ask
            .wait_timeout_while(s, at_most, |s| !s.stop)
            .expect("a follower lock poisoned by a panic"),
    );
}

/// `m` locked; a lock poisoned by a panic on another thread panics here too.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means the waiting thread or a task panicked holding it: the follower stops"
    )]
    m.lock().expect("a follower lock poisoned by a panic")
}

/// Wait until `fd` reports a change (then read its events), `stop` is readable or closed, or `at_most` passed.
#[cfg(target_os = "linux")]
fn wait_inotify(fd: &OwnedFd, stop: Option<&OwnedFd>, at_most: Duration) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec::try_from(at_most).ok();
    let mut fds = vec![PollFd::new(fd, PollFlags::IN)];
    if let Some(s) = stop {
        fds.push(PollFd::new(s, PollFlags::IN));
    }
    // an interrupted or failed poll wakes early: the follower reads again and waits again
    if poll(&mut fds, timeout.as_ref()).is_ok_and(|n| n > 0) {
        drain(fd);
    }
}

/// Bytes of inotify events read at once.
#[cfg(target_os = "linux")]
const EVENTS_BUF: usize = 4096;

/// An inotify watch on `dir` for files created, written, cut back, renamed into it; None when one can't be had.
#[cfg(target_os = "linux")]
fn inotify(dir: &Path) -> Option<OwnedFd> {
    use rustix::fs::inotify::{CreateFlags, WatchFlags, add_watch, init};
    let fd = init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).ok()?;
    let flags = WatchFlags::CREATE
        | WatchFlags::MODIFY
        | WatchFlags::CLOSE_WRITE
        | WatchFlags::MOVED_TO
        | WatchFlags::ATTRIB;
    add_watch(&fd, dir, flags).ok()?;
    Some(fd)
}

/// Read the events waiting, which say only that something changed.
#[cfg(target_os = "linux")]
fn drain(fd: &OwnedFd) {
    let mut buf = [0u8; EVENTS_BUF];
    while rustix::io::read(fd, &mut buf).is_ok_and(|n| n > 0) {}
}

#[cfg(test)]
mod tests {
    use ww_tape::PieceTapes;

    use super::super::LocalChain;
    use super::*;

    /// The reader looks at the files once more after the watch is made, and only then.
    #[test]
    fn a_watch_is_new_once() {
        let files = LocalChain::new(&std::env::temp_dir(), PieceTapes::Each);
        let wake = Wake::new();
        assert!(wake.is_new(&files));
        assert!(!wake.is_new(&files));

        // made by the question whether changes wake it: the read before the next wait is after it
        let asked = Wake::new();
        let _ = asked.watches(&files);
        assert!(!asked.is_new(&files));
    }
}
