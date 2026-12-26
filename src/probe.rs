//! Filesystem calls that can block forever, run with a timeout.
//!
//! stat, statvfs and path resolution wait for the filesystem to answer. A dead
//! NFS hard mount, a stuck FUSE daemon (ntfs-3g, exfat-fuse) or a failing disk
//! can keep them waiting indefinitely, and only SIGKILL helps. The sampling
//! thread therefore never makes such calls itself: a bounded worker pool does,
//! and a mount that does not answer in time is reported as not responding and
//! skipped until its outstanding call returns. Healthy samples reuse warm idle
//! worker threads; each hung mount holds at most one blocked thread, and the
//! number of hung mounts tracked is bounded, so leaked threads stay bounded too.

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant},
};

use crate::mounts::{self, Usage};

/// Per-call deadline and the total mount-probe budget of one sample.
pub const CALL_TIMEOUT: Duration = Duration::from_millis(500);
/// Total outstanding calls, including those that have exceeded their deadline.
const MAX_HUNG: usize = 64;
/// Calls still within their deadline; expired calls cannot occupy every lane.
const MAX_CONCURRENT: usize = 8;

type Task<R> = (PathBuf, fn(&Path) -> R, mpsc::Sender<(PathBuf, R)>);
type Reply<R> = (mpsc::Sender<(PathBuf, R)>, (PathBuf, R));

struct PoolState<R> {
    queue: VecDeque<Task<R>>,
    busy: usize,
    live: usize,
    closed: bool,
}

struct WorkerPool<R> {
    name: &'static str,
    max_workers: usize,
    max_idle: usize,
    shared: Arc<(Mutex<PoolState<R>>, Condvar)>,
}

impl<R: Send + 'static> WorkerPool<R> {
    fn new(name: &'static str, max_workers: usize, max_idle: usize) -> Self {
        Self {
            name,
            max_workers,
            max_idle,
            shared: Arc::new((
                Mutex::new(PoolState {
                    queue: VecDeque::new(),
                    busy: 0,
                    live: 0,
                    closed: false,
                }),
                Condvar::new(),
            )),
        }
    }

    fn submit(&self, item: Task<R>) -> bool {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        let available = state.live.saturating_sub(state.busy);
        if available > state.queue.len() {
            state.queue.push_back(item);
            cvar.notify_one();
            return true;
        }
        if state.live >= self.max_workers {
            return false;
        }
        state.queue.push_back(item);
        state.live += 1;
        let shared = Arc::clone(&self.shared);
        let max_idle = self.max_idle;
        let spawned = std::thread::Builder::new()
            .name(self.name.into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let (lock, cvar) = &*shared;
                let mut reply: Option<Reply<R>> = None;
                loop {
                    let next = {
                        let mut state = lock.lock().unwrap();
                        if reply.is_some() {
                            state.busy -= 1;
                        }
                        if state.queue.is_empty()
                            && !state.closed
                            && state.live.saturating_sub(state.busy) > max_idle
                        {
                            if let Some((sender, message)) = reply.take() {
                                let _ = sender.send(message);
                            }
                            state.live -= 1;
                            return;
                        }
                        while state.queue.is_empty() && !state.closed {
                            if let Some((sender, message)) = reply.take() {
                                let _ = sender.send(message);
                            }
                            state = cvar.wait(state).unwrap();
                            if state.queue.is_empty()
                                && !state.closed
                                && state.live.saturating_sub(state.busy) > max_idle
                            {
                                state.live -= 1;
                                return;
                            }
                        }
                        if let Some((sender, message)) = reply.take() {
                            let _ = sender.send(message);
                        }
                        if state.queue.is_empty() && state.closed {
                            state.live -= 1;
                            return;
                        }
                        let task = state.queue.pop_front();
                        if task.is_some() {
                            state.busy += 1;
                        }
                        task
                    };
                    if let Some((path, work, sender)) = next {
                        let value = work(&path);
                        reply = Some((sender, (path, value)));
                    }
                }
            });
        if spawned.is_ok() {
            cvar.notify_one();
            true
        } else {
            state.live -= 1;
            if state.live == 0 {
                state.queue.pop_back();
                false
            } else {
                cvar.notify_one();
                true
            }
        }
    }
}

impl<R> Drop for WorkerPool<R> {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.closed = true;
            cvar.notify_all();
        }
    }
}

/// What the blocking calls found out about one mount point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The mount point is a directory; Docker binds single files such as
    /// /etc/hosts, which are not filesystems to show. None means metadata
    /// could not be read; such mounts must remain visible as unavailable.
    pub is_dir: Option<bool>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(Probe),
    /// The call did not return in time, or an earlier call still has not.
    NotResponding,
}

pub type ProbeFn = fn(&Path) -> Probe;

/// The real calls: lstat on the mount point, statvfs on directories.
pub fn probe_mount(path: &Path) -> Probe {
    let is_dir = fs::symlink_metadata(path)
        .ok()
        .map(|metadata| metadata.is_dir());
    Probe {
        is_dir,
        usage: (is_dir == Some(true))
            .then(|| mounts::statvfs(path))
            .flatten(),
    }
}

pub struct MountProber {
    probe: ProbeFn,
    /// Both the per-call deadline and the total budget of a sample. The
    /// constructor baseline and first helper request each spend at most one
    /// budget, comfortably below the helper's ten-second reply deadline.
    timeout: Duration,
    /// At most one outstanding call per path. Its result remains in the
    /// channel across samples, including after it was reported unavailable.
    pending: HashMap<PathBuf, Instant>,
    sender: mpsc::Sender<(PathBuf, Probe)>,
    receiver: mpsc::Receiver<(PathBuf, Probe)>,
    pool: WorkerPool<Probe>,
    /// Rotate launches so an early set of slow paths cannot starve later ones.
    next_start: usize,
}

impl Default for MountProber {
    fn default() -> Self {
        Self::new(probe_mount, CALL_TIMEOUT)
    }
}

impl MountProber {
    pub fn new(probe: ProbeFn, timeout: Duration) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            probe,
            timeout,
            pending: HashMap::new(),
            sender,
            receiver,
            pool: WorkerPool::new("dwtop-probe", MAX_HUNG, MAX_CONCURRENT),
            next_start: 0,
        }
    }

    /// Mount points currently waiting for an outstanding call.
    pub fn hung(&self) -> usize {
        self.pending.len()
    }

    fn accept(
        &mut self,
        message: (PathBuf, Probe),
        requested: &HashSet<PathBuf>,
        results: &mut HashMap<PathBuf, Outcome>,
    ) {
        let (path, probe) = message;
        self.pending.remove(&path);
        if requested.contains(&path) {
            results.insert(path, Outcome::Done(probe));
        }
    }

    fn drain(&mut self, requested: &HashSet<PathBuf>, results: &mut HashMap<PathBuf, Outcome>) {
        while let Ok(message) = self.receiver.try_recv() {
            self.accept(message, requested, results);
        }
    }

    /// Probe paths within one shared deadline. A bounded number of calls run
    /// concurrently; calls that exceed the deadline remain outstanding and
    /// are never restarted until their result arrives. Late results are used
    /// on the next sample instead of being lost or immediately reprobed.
    pub fn probe_all(&mut self, paths: &[PathBuf]) -> Vec<Outcome> {
        let deadline = Instant::now() + self.timeout;
        let requested: HashSet<_> = paths.iter().cloned().collect();
        let mut results = HashMap::new();
        self.drain(&requested, &mut results);
        let mut queued = HashSet::new();
        let start = self.next_start % paths.len().max(1);
        let mut todo: VecDeque<_> = (0..paths.len())
            .map(|offset| (start + offset) % paths.len())
            .filter_map(|index| {
                let path = &paths[index];
                (!results.contains_key(path)
                    && !self.pending.contains_key(path)
                    && queued.insert(path.clone()))
                .then(|| (index, path.clone()))
            })
            .collect();
        loop {
            self.drain(&requested, &mut results);
            if Instant::now() >= deadline {
                break;
            }
            let mut active = self
                .pending
                .values()
                .filter(|started| started.elapsed() < self.timeout)
                .count();
            while active < MAX_CONCURRENT && self.pending.len() < MAX_HUNG {
                let Some((index, path)) = todo.pop_front() else {
                    break;
                };
                self.next_start = index + 1;
                let started = Instant::now();
                if self
                    .pool
                    .submit((path.clone(), self.probe, self.sender.clone()))
                {
                    self.pending.insert(path, started);
                    active += 1;
                } else {
                    results.insert(path, Outcome::NotResponding);
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
            self.drain(&requested, &mut results);
            // Only wait for calls that can still answer in time. Old stalled
            // calls do not add another wait, including when all slots are full.
            let now = Instant::now();
            let next_call_deadline = self
                .pending
                .iter()
                .filter(|(path, _)| requested.contains(*path) || !todo.is_empty())
                .map(|(_, started)| *started + self.timeout)
                .filter(|end| *end > now)
                .min();
            let Some(end) = next_call_deadline else {
                // Completed calls freed lanes: start queued paths immediately.
                if !todo.is_empty() && self.pending.len() < MAX_HUNG && now < deadline {
                    continue;
                }
                break;
            };
            // Draining may have freed a lane before all queued mounts started.
            if !todo.is_empty()
                && self.pending.len() < MAX_HUNG
                && self
                    .pending
                    .values()
                    .filter(|started| started.elapsed() < self.timeout)
                    .count()
                    < MAX_CONCURRENT
            {
                continue;
            }
            match self
                .receiver
                .recv_timeout(end.min(deadline).saturating_duration_since(now))
            {
                Ok(message) => self.accept(message, &requested, &mut results),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.drain(&requested, &mut results);
        paths
            .iter()
            .map(|path| results.get(path).copied().unwrap_or(Outcome::NotResponding))
            .collect()
    }
}

type ResolveFn = fn(&Path) -> Option<PathBuf>;

fn canonicalize(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

/// One-shot filesystem operations share a global bound. A timed-out worker
/// retains its slot until the actual operation returns; dropping a receiver
/// never pretends to cancel a blocked kernel call.
const MAX_ONE_SHOT_WORKERS: usize = 8;
static ONE_SHOT_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct WorkerSlot(&'static std::sync::atomic::AtomicUsize);

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Run a blocking operation in a bounded worker. None means no worker slot,
/// thread creation failure, or no reply within the deadline. The caller must
/// keep its error/fallback behavior safe for all three unavailable outcomes.
pub fn run_with_timeout<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
    timeout: Duration,
) -> Option<T> {
    run_with_timeout_in_pool(operation, timeout, &ONE_SHOT_WORKERS)
}

fn run_with_timeout_in_pool<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
    timeout: Duration,
    workers: &'static std::sync::atomic::AtomicUsize,
) -> Option<T> {
    if timeout.is_zero() {
        return None;
    }
    let mut count = workers.load(std::sync::atomic::Ordering::Acquire);
    loop {
        if count >= MAX_ONE_SHOT_WORKERS {
            return None;
        }
        match workers.compare_exchange_weak(
            count,
            count + 1,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(current) => count = current,
        }
    }
    let slot = WorkerSlot(workers);
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("dwtop-resolve".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let _slot = slot;
            let _ = sender.send(operation());
        })
        .ok()?;
    receiver.recv_timeout(timeout).ok()
}

/// Resolve `path` with a timeout. `None` while it has not answered.
pub fn resolve_with_timeout(path: &Path, timeout: Duration) -> Option<PathBuf> {
    let owned = path.to_owned();
    run_with_timeout(move || canonicalize(&owned), timeout).flatten()
}

const MAX_RESOLVERS: usize = 8;
const MAX_RESOLVED_PATHS: usize = 64;
const RESOLVE_REFRESH: Duration = Duration::from_secs(2);

struct ResolvedPath {
    value: Option<PathBuf>,
    checked: Instant,
}

/// Cached symlink resolution of the home path, done off the sampling thread.
/// Outstanding workers remain tracked across path changes, including after
/// their deadlines. Results refresh periodically; a stale successful result
/// remains usable while a refresh is outstanding.
pub struct Resolver {
    resolve: ResolveFn,
    timeout: Duration,
    refresh: Duration,
    cached: HashMap<PathBuf, ResolvedPath>,
    pending: HashMap<PathBuf, Instant>,
    sender: mpsc::Sender<(PathBuf, Option<PathBuf>)>,
    receiver: mpsc::Receiver<(PathBuf, Option<PathBuf>)>,
    pool: WorkerPool<Option<PathBuf>>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new(canonicalize, Duration::from_millis(200))
    }
}

impl Resolver {
    pub fn new(resolve: ResolveFn, timeout: Duration) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            resolve,
            timeout,
            refresh: RESOLVE_REFRESH,
            cached: HashMap::new(),
            pending: HashMap::new(),
            sender,
            receiver,
            pool: WorkerPool::new("dwtop-resolve", MAX_RESOLVERS, 2),
        }
    }

    fn accept(&mut self, (path, value): (PathBuf, Option<PathBuf>)) {
        self.pending.remove(&path);
        if !self.cached.contains_key(&path)
            && self.cached.len() >= MAX_RESOLVED_PATHS
            && let Some(oldest) = self
                .cached
                .iter()
                .min_by_key(|(_, item)| item.checked)
                .map(|(path, _)| path.clone())
        {
            self.cached.remove(&oldest);
        }
        self.cached.insert(
            path,
            ResolvedPath {
                value,
                checked: Instant::now(),
            },
        );
    }

    fn drain(&mut self) {
        while let Ok(message) = self.receiver.try_recv() {
            self.accept(message);
        }
    }

    pub fn resolve(&mut self, path: &Path) -> PathBuf {
        self.drain();
        let fresh = self
            .cached
            .get(path)
            .is_some_and(|cached| cached.checked.elapsed() < self.refresh);
        if !fresh && !self.pending.contains_key(path) && self.pending.len() < MAX_RESOLVERS {
            let started = Instant::now();
            if self
                .pool
                .submit((path.to_owned(), self.resolve, self.sender.clone()))
            {
                self.pending.insert(path.to_owned(), started);
            }
        }
        // Never spend another timeout on an already expired worker. Other
        // paths' late answers free slots and enter the bounded cache too.
        while let Some(started) = self.pending.get(path).copied() {
            let remaining = (started + self.timeout).saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self.receiver.recv_timeout(remaining) {
                Ok(message) => self.accept(message),
                Err(_) => break,
            }
        }
        self.drain();
        self.cached
            .get(path)
            .and_then(|cached| cached.value.clone())
            .unwrap_or_else(|| mounts::lexical(path))
    }
}
