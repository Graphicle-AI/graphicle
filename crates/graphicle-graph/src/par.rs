// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/rcfile.py
//! Order-preserving parallel map for per-file work (hashing, classification,
//! cache reads). Results come back in input order, so callers that apply side
//! effects afterwards (index updates, counters, lists) do so exactly as a
//! sequential loop would.

use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

/// Stack size of every thread that parses or extracts source files: the
/// engine program's command thread, the extraction and resolution workers
/// and the live-watch threads. The tree-sitter walkers recurse once or more
/// per level of a syntax tree, up to
/// [`crate::extractors::base::MAX_TREE_DEPTH`] levels; Rust's default for a
/// spawned thread is 2 MiB and a main thread usually has 8 MiB.
pub const PARSE_STACK: usize = 32 << 20;

const MAX_POOL_WORKERS: usize = 64;
const REAPER_QUEUE_CAP: usize = 64;

thread_local! {
    /// Whether this thread was started with [`PARSE_STACK`] by this crate.
    static ON_PARSE_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether this thread is a persistent worker inside [`PARSE_POOL`].
    static IN_POOL_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread has [`PARSE_STACK`] (it was started by
/// [`spawn_parse_thread`], [`spawn_scoped_parse`] or [`with_parse_stack`]).
pub fn on_parse_stack() -> bool {
    ON_PARSE_STACK.with(std::cell::Cell::get)
}

/// Record that the calling thread, which its starter gave [`PARSE_STACK`],
/// has it.
pub(crate) fn mark_parse_stack() {
    ON_PARSE_STACK.with(|on| on.set(true));
}

fn parse_builder() -> std::thread::Builder {
    std::thread::Builder::new().stack_size(PARSE_STACK)
}

/// Start a named thread with [`PARSE_STACK`] (a live-watch thread).
pub fn spawn_parse_thread<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    parse_builder().name(name.into()).spawn(move || {
        mark_parse_stack();
        f()
    })
}

/// `lock`'s value, also when a thread panicked while it held it: the maps
/// guarded this way hold only whole entries, and one file's panic must not
/// fail every later file of the process.
pub(crate) fn held<T: ?Sized>(lock: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `scope.spawn(f)` with [`PARSE_STACK`], or the system's refusal (out of
/// memory or threads): a caller runs the work another way instead of
/// panicking, as [`pool`] and [`with_parse_stack`] do.
pub fn spawn_scoped_parse<'scope, 'env, T: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    f: impl FnOnce() -> T + Send + 'scope,
) -> std::io::Result<std::thread::ScopedJoinHandle<'scope, T>> {
    #[cfg(test)]
    if REFUSE_SPAWNS.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("thread refused (test)"));
    }
    #[cfg(test)]
    if let Some(left) = SPAWNS_LEFT.with(std::cell::Cell::get) {
        if left == 0 {
            return Err(std::io::Error::other("thread refused (test)"));
        }
        SPAWNS_LEFT.with(|spawns| spawns.set(Some(left - 1)));
    }
    parse_builder().spawn_scoped(scope, move || {
        mark_parse_stack();
        f()
    })
}

#[cfg(test)]
thread_local! {
    /// Tests: [`spawn_scoped_parse`] on this thread fails as when the system
    /// refuses a thread.
    pub(crate) static REFUSE_SPAWNS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: how many more threads [`spawn_scoped_parse`] on this thread
    /// starts before the system refuses the rest (`None`: no limit).
    pub(crate) static SPAWNS_LEFT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Run `work` on up to `workers` [`PARSE_STACK`] threads at once and return
/// what each returned. Every thread runs the same loop over a shared queue,
/// so any number of them finishes the work: a thread the system refuses
/// leaves the work to the others, and when it refuses them all, `work` runs
/// once on this thread instead ([`with_parse_stack`]). A panic in `work`
/// resumes on the caller.
pub fn pool<R: Send>(workers: usize, work: impl Fn() -> R + Sync) -> Vec<R> {
    started_workers(workers, &work).unwrap_or_else(|| vec![with_parse_stack(&work)])
}

/// [`pool`], except when the system refuses every thread: then `work` runs
/// once on a thread with [`PARSE_STACK`] (this one when it has it), or the
/// refusal comes back ([`try_with_parse_stack`]), so a library caller on a
/// smaller stack gets the error instead of the work running on its stack.
/// Threads that do start run the work as in [`pool`].
pub fn try_pool<R: Send>(workers: usize, work: impl Fn() -> R + Sync) -> std::io::Result<Vec<R>> {
    match started_workers(workers, &work) {
        Some(out) => Ok(out),
        None => try_with_parse_stack(&work).map(|out| vec![out]),
    }
}

fn test_take_spawn_budget() -> std::io::Result<()> {
    #[cfg(test)]
    {
        if REFUSE_SPAWNS.with(std::cell::Cell::get) {
            return Err(std::io::Error::other("thread refused (test)"));
        }
        if let Some(left) = SPAWNS_LEFT.with(std::cell::Cell::get) {
            if left == 0 {
                return Err(std::io::Error::other("thread refused (test)"));
            }
            SPAWNS_LEFT.with(|spawns| spawns.set(Some(left - 1)));
        }
    }
    Ok(())
}

struct DoneSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl DoneSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn signal(&self) {
        let mut guard = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = true;
        self.cv.notify_one();
    }

    fn wait(&self) {
        let mut guard = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*guard {
            guard = self
                .cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

struct RawJob {
    ctx: *const (),
    run: unsafe fn(*const ()),
    done: Arc<DoneSignal>,
}

// SAFETY: `RawJob` is only handed to a pool worker while a stack-allocated guard
// on the dispatching thread blocks on `done.wait()` before any borrowed state in
// `ctx` drops or moves, and `run` only touches `Sync`/`Send`-guarded state.
unsafe impl Send for RawJob {}

struct WorkerSlot {
    state: Mutex<Option<RawJob>>,
    cv: Condvar,
}

impl WorkerSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn dispatch(&self, job: RawJob) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        debug_assert!(guard.is_none());
        *guard = Some(job);
        self.cv.notify_one();
    }
}

struct ParsePool {
    idle: Mutex<Vec<Arc<WorkerSlot>>>,
    spawned: AtomicUsize,
}

impl ParsePool {
    const fn new() -> Self {
        Self {
            idle: Mutex::new(Vec::new()),
            spawned: AtomicUsize::new(0),
        }
    }

    fn acquire_worker(&'static self) -> Option<Arc<WorkerSlot>> {
        if let Some(slot) = self
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()
        {
            return Some(slot);
        }
        let reserved = self
            .spawned
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_POOL_WORKERS).then_some(n + 1)
            })
            .is_ok();
        if !reserved {
            return None;
        }
        let slot = WorkerSlot::new();
        let worker_slot = Arc::clone(&slot);
        match parse_builder()
            .name("graphicle-pool".into())
            .spawn(move || {
                mark_parse_stack();
                IN_POOL_WORKER.with(|on| on.set(true));
                loop {
                    let job = {
                        let mut guard = worker_slot
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while guard.is_none() {
                            guard = worker_slot
                                .cv
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        guard.take()
                    };
                    if let Some(job) = job {
                        // SAFETY: The caller's `BatchGuard` / `HopGuard` waits unconditionally
                        // on `job.done` before `job.ctx` is dropped or moved.
                        unsafe { (job.run)(job.ctx) };
                        self.return_idle(Arc::clone(&worker_slot));
                        job.done.signal();
                    }
                }
            }) {
            Ok(_) => Some(slot),
            Err(_) => {
                self.spawned.fetch_sub(1, Ordering::AcqRel);
                None
            }
        }
    }

    fn return_idle(&self, slot: Arc<WorkerSlot>) {
        self.idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slot);
    }
}

static PARSE_POOL: ParsePool = ParsePool::new();

struct BatchGuard {
    dones: Vec<Arc<DoneSignal>>,
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        for done in &self.dones {
            done.wait();
        }
    }
}

struct HopGuard {
    done: Arc<DoneSignal>,
}

impl Drop for HopGuard {
    fn drop(&mut self) {
        self.done.wait();
    }
}

struct SlotCtx<'a, R, F> {
    work: &'a F,
    overrides: &'a crate::rcfile::Snapshot,
    out: Mutex<Option<std::thread::Result<R>>>,
}

unsafe fn run_batch_slot<R: Send, F: Fn() -> R + Sync>(ptr: *const ()) {
    // SAFETY: `ptr` points to an initialized element of `contexts` kept stationary
    // on the caller's stack until `BatchGuard::drop` completes after `done.signal()`.
    let ctx = unsafe { &*ptr.cast::<SlotCtx<'_, R, F>>() };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _overrides = ctx.overrides.install_scoped();
        (ctx.work)()
    }));
    *ctx.out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(res);
}

struct HopCtx<F, T> {
    input: Mutex<Option<(F, Carried)>>,
    out: Mutex<Option<std::thread::Result<(T, Notes)>>>,
}

unsafe fn run_hop_slot<T: Send, F: FnOnce() -> T + Send>(ptr: *const ()) {
    // SAFETY: `ptr` points to `HopCtx<F, T>` kept stationary on the caller's stack
    // until `HopGuard::drop` completes after `done.signal()`.
    let ctx = unsafe { &*ptr.cast::<HopCtx<F, T>>() };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (f, carried) = ctx
            .input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the parse thread takes the work once");
        let _restore_rc = crate::rcfile::snapshot().install_scoped();
        let before = carried.overrides.clone();
        (carried.run(f), Notes::take(&before))
    }));
    *ctx.out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(res);
}

/// What each of up to `workers` [`PARSE_STACK`] threads running `work`
/// returned, or `None` when the system refused them all.
fn started_workers<R: Send, F: Fn() -> R + Sync>(workers: usize, work: &F) -> Option<Vec<R>> {
    if IN_POOL_WORKER.with(std::cell::Cell::get) {
        return None;
    }
    let requested = workers.max(1);
    let mut slots = Vec::with_capacity(requested);
    for _ in 0..requested {
        if test_take_spawn_budget().is_err() {
            break;
        }
        let Some(slot) = PARSE_POOL.acquire_worker() else {
            break;
        };
        slots.push(slot);
    }
    if slots.is_empty() {
        return None;
    }
    let overrides = crate::rcfile::snapshot();
    let contexts: Vec<SlotCtx<'_, R, F>> = (0..slots.len())
        .map(|_| SlotCtx {
            work,
            overrides: &overrides,
            out: Mutex::new(None),
        })
        .collect();
    let mut guard = BatchGuard {
        dones: Vec::with_capacity(slots.len()),
    };
    for (slot, ctx) in slots.into_iter().zip(contexts.iter()) {
        let done = DoneSignal::new();
        guard.dones.push(Arc::clone(&done));
        slot.dispatch(RawJob {
            ctx: (ctx as *const SlotCtx<'_, R, F>).cast::<()>(),
            run: run_batch_slot::<R, F>,
            done,
        });
    }
    drop(guard);

    let mut out = Vec::with_capacity(contexts.len());
    let mut first_panic = None;
    for ctx in &contexts {
        let res = ctx
            .out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("worker produced a result");
        match res {
            Ok(val) => out.push(val),
            Err(payload) => {
                if first_panic.is_none() {
                    first_panic = Some(payload);
                }
            }
        }
    }
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
    Some(out)
}

/// The calling thread's scoped state that work moved to a parse thread
/// still needs: `.graphiclerc` language overrides, the program name, the
/// extractors' scan roots, the JavaScript source corpus and the extraction
/// root its caller named.
struct Carried {
    overrides: crate::rcfile::Snapshot,
    program: &'static str,
    markdown_root: Option<std::path::PathBuf>,
    engine_root: Option<std::path::PathBuf>,
    corpus: Option<crate::extractors::resolution_js::SourceCorpus>,
    named_root: Option<crate::fsutil::NamedPaths>,
    #[cfg(test)]
    json_only: bool,
}

impl Carried {
    fn here() -> Self {
        Self {
            overrides: crate::rcfile::snapshot(),
            program: crate::cli::program(),
            markdown_root: crate::extractors::markdown::active_scan_root(),
            engine_root: crate::extractors::engine::active_scan_root(),
            corpus: crate::extractors::resolution_js::current_source_corpus(),
            named_root: crate::fsutil::named_root(),
            #[cfg(test)]
            json_only: crate::resolver_registry::json_only(),
        }
    }

    fn run<T>(self, f: impl FnOnce() -> T) -> T {
        self.overrides.install();
        #[cfg(test)]
        crate::resolver_registry::JSON_ONLY.with(|flag| flag.set(self.json_only));
        let _markdown = crate::extractors::markdown::carry_scan_root(self.markdown_root);
        let _engine = crate::extractors::engine::enter_scan_root(self.engine_root.as_deref());
        let _corpus = crate::extractors::resolution_js::enter_source_corpus(self.corpus);
        let _named = crate::fsutil::carry_named_root(self.named_root);
        crate::cli::with_program(self.program, f)
    }
}

/// Run `f` with [`PARSE_STACK`]: here when this thread has it, else on a
/// thread of its own that sees the caller's language overrides, program
/// name, scan roots and source corpus, as a worker does; overrides that `f`
/// sets are the caller's from then on. A panic in `f` resumes on the caller. When the system refuses the thread, `f` runs here
/// on the caller's stack ([`try_with_parse_stack`] reports the refusal
/// instead).
pub fn with_parse_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    match on_parse_thread(f) {
        Ok(out) => out,
        Err((f, e)) => {
            log::debug!("no parse thread ({e}); running on the caller's stack");
            f()
        }
    }
}

/// [`with_parse_stack`], or the system's refusal of the thread.
pub fn try_with_parse_stack<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    on_parse_thread(f).map_err(|(_, e)| e)
}

/// What a caller reads on its own thread after a call that ran on another,
/// taken there and added here: the language overrides that the call set, and
/// what the tests count.
struct Notes {
    overrides: Option<crate::rcfile::Snapshot>,
    #[cfg(test)]
    native_runs: Vec<&'static str>,
}
impl Notes {
    fn take(before: &crate::rcfile::Snapshot) -> Self {
        Self {
            overrides: before.replaced(),
            #[cfg(test)]
            native_runs: crate::extract_members::NATIVE_RUNS
                .with(|runs| std::mem::take(&mut *runs.borrow_mut())),
        }
    }
    fn add(self) {
        if let Some(overrides) = self.overrides {
            overrides.install();
        }
        #[cfg(test)]
        crate::extract_members::NATIVE_RUNS.with(|runs| runs.borrow_mut().extend(self.native_runs));
    }
}

/// `f` on a [`PARSE_STACK`] thread (this one when it has it), or `f` back
/// with the system's refusal of the thread.
fn on_parse_thread<T: Send, F: FnOnce() -> T + Send>(f: F) -> Result<T, (F, std::io::Error)> {
    if on_parse_stack() {
        return Ok(f());
    }
    if let Err(e) = test_take_spawn_budget() {
        return Err((f, e));
    }
    let carried = Carried::here();
    if let Some(slot) = PARSE_POOL.acquire_worker() {
        let ctx = HopCtx {
            input: Mutex::new(Some((f, carried))),
            out: Mutex::new(None),
        };
        let done = DoneSignal::new();
        let guard = HopGuard {
            done: Arc::clone(&done),
        };
        slot.dispatch(RawJob {
            ctx: (&ctx as *const HopCtx<F, T>).cast::<()>(),
            run: run_hop_slot::<T, F>,
            done,
        });
        drop(guard);
        return match ctx
            .out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the parse thread produces an outcome")
        {
            Ok((out, notes)) => {
                notes.add();
                Ok(out)
            }
            Err(payload) => std::panic::resume_unwind(payload),
        };
    }
    // Pool is saturated by other callers: fall back to a one-off scoped parse thread.
    // `f` stays here until the thread takes it, so a refused thread hands it
    // back.
    let slot = Mutex::new(Some((f, carried)));
    std::thread::scope(|scope| {
        let spawned = parse_builder().spawn_scoped(scope, || {
            mark_parse_stack();
            let taken = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            taken.map(|(f, carried)| {
                let before = carried.overrides.clone();
                (carried.run(f), Notes::take(&before))
            })
        });
        match spawned {
            Ok(handle) => match handle.join() {
                Ok(Some((out, notes))) => {
                    notes.add();
                    Ok(out)
                }
                Ok(None) => unreachable!("the parse thread takes the work once"),
                Err(e) => std::panic::resume_unwind(e),
            },
            Err(e) => {
                let (f, _) = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .expect("a refused thread leaves the work");
                Err((f, e))
            }
        }
    })
}

/// Worker threads for per-file work: `requested`, else `GRAPHICLE_MAX_WORKERS`,
/// else the available parallelism; at least 1.
pub fn workers(requested: Option<usize>) -> usize {
    requested
        .or_else(|| {
            std::env::var("GRAPHICLE_MAX_WORKERS")
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
        })
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(4)
        })
        .max(1)
}

/// Worker threads for work dominated by opening and reading files rather
/// than computing on them (hashing every file for the manifest). On macOS,
/// opens from more than about six threads contend in the kernel: measured on
/// an M3 Pro, reading and hashing 11k files took 0.44 s on 4-6 threads and
/// 0.67 s on 12-16. Elsewhere this is `workers`. `GRAPHICLE_MAX_WORKERS` still
/// caps it; results never depend on it.
pub fn io_workers() -> usize {
    let workers = workers(None);
    if cfg!(target_os = "macos") {
        workers.min(6)
    } else {
        workers
    }
}

/// Apply `f` to every item on up to `workers` threads and return the results
/// in item order. Runs inline for one worker or a handful of items. Items are
/// claimed in small batches from a shared counter, so uneven items (a large
/// file among small ones) do not leave threads idle; each thread keeps its
/// results locally, so no lock is taken per item.
pub fn map<T: Sync, R: Send>(items: &[T], workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    map_with(items, workers, || (), |_, item| f(item))
}

/// [`map`] with scratch state per thread (`init` runs once on each), for memo
/// tables that only speed up a computation whose result does not depend on
/// them.
pub fn map_with<T: Sync, S, R: Send>(
    items: &[T],
    workers: usize,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let workers = workers.clamp(1, items.len().max(1));
    if workers == 1 || items.len() < 16 {
        let mut state = init();
        return items.iter().map(|item| f(&mut state, item)).collect();
    }
    let batch = (items.len() / (workers * 8)).clamp(1, 64);
    let next = AtomicUsize::new(0);
    // Workers see the caller's `.graphiclerc` language overrides, as the
    // reference's pool initializer hands its workers the parent's.
    let overrides = crate::rcfile::snapshot();
    let parts = pool(workers, || {
        overrides.install();
        let mut state = init();
        let mut out = Vec::new();
        loop {
            let start = next.fetch_add(batch, Ordering::Relaxed);
            if start >= items.len() {
                break;
            }
            let end = (start + batch).min(items.len());
            for (offset, item) in items[start..end].iter().enumerate() {
                out.push((start + offset, f(&mut state, item)));
            }
        }
        out
    });
    let mut slots = (0..items.len()).map(|_| None).collect::<Vec<Option<R>>>();
    for (i, r) in parts.into_iter().flatten() {
        slots[i] = Some(r);
    }
    slots
        .into_iter()
        .map(|r| r.expect("every item is mapped once"))
        .collect()
}

fn reaper_sender() -> &'static mpsc::SyncSender<Box<dyn FnOnce() + Send>> {
    static REAPER: OnceLock<mpsc::SyncSender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(REAPER_QUEUE_CAP);
        let _ = std::thread::Builder::new()
            .name("graphicle-release".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    task();
                }
            });
        tx
    })
}

/// Free `value` on a single bounded background reaper thread: releasing a
/// corpus worth of small allocations takes tens of milliseconds that nothing
/// needs to wait for. (If the reaper queue is full or unavailable, the value
/// is freed inline on the caller's thread.)
pub fn drop_later<T: Send + 'static>(value: T) {
    let task: Box<dyn FnOnce() + Send> = Box::new(move || drop(value));
    match reaper_sender().try_send(task) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(task) | mpsc::TrySendError::Disconnected(task)) => task(),
    }
}

// The executable's allocator is mimalloc (main.rs). libmimalloc-sys declares
// `mi_collect` only with its `extended` feature, but the C library it links
// always defines it; the `use` keeps that library linked into builds of this
// crate alone (its tests).
use libmimalloc_sys as _;
unsafe extern "C" {
    /// Free the calling thread's empty mimalloc pages and, with `force`,
    /// return every page already handed back to mimalloc's arenas (by any
    /// thread) to the operating system now instead of after the purge delay
    /// (mimalloc v3, the version the lock file builds). Safe at any time on
    /// any thread: it only touches memory no live allocation uses, and it
    /// returns at once on a thread that never allocated through mimalloc (so
    /// under an embedder's own global allocator it does nothing).
    safe fn mi_collect(force: bool);
}

/// Return the memory that freed allocations left behind to the operating
/// system now. mimalloc keeps freed pages for its purge delay before it
/// returns them, so that they can be reused: [`PURGE_DELAY_MS`] while a run is
/// frugal (see [`configure_allocator`]), a second after that. `extract` calls
/// this once, between the build and clustering: by then the parse workers'
/// scratch memory, assembly's tables and the extraction records the build
/// consumed are all freed, and clustering and the export would otherwise
/// allocate on top of them (tokio with the one-second delay: 251 to 203 MiB at
/// the peak). Where a stage takes longer than the delay (Kubernetes) the
/// pages are gone or reused by the time the next peak comes, so a call costs
/// time (up to 0.3 s there) without lowering any peak; calls at the other
/// stage boundaries were measured and dropped for that reason. Output never
/// depends on it.
pub fn trim() {
    let _profiled = crate::profile::span("alloc.trim");
    mi_collect(true);
}

// mimalloc's option number for the purge delay, from `mi_option_e`
// (include/mimalloc.h) of the mimalloc that Cargo.lock builds, 3.3.2
// (libmimalloc-sys 0.1.49 without its `v2` feature). libmimalloc-sys declares
// the option functions only with its `extended` feature; the C library always
// defines them. `allocator_options_are_mimallocs` checks the number against
// the library's default.
const MI_OPTION_PURGE_DELAY: std::ffi::c_int = 15;

unsafe extern "C" {
    /// A mimalloc option's value: its MIMALLOC_<NAME> environment variable,
    /// read once, else its default.
    safe fn mi_option_get(option: std::ffi::c_int) -> std::ffi::c_long;
    /// Change a mimalloc option's value unless its MIMALLOC_<NAME>
    /// environment variable set it. mimalloc reads the purge delay each time
    /// it frees pages, so a change applies from then on.
    safe fn mi_option_set_default(option: std::ffi::c_int, value: std::ffi::c_long);
}

/// The purge delay of a frugal run, in milliseconds: how long memory handed
/// back to mimalloc's arenas stays resident before it returns to the
/// operating system. mimalloc's own default is 1,000 ms. A small repository's
/// run is a few phases of tens or hundreds of milliseconds, each freeing what
/// the one before built, so with the default a phase allocates on top of the
/// previous phases' pages and the peak counts several phases at once.
pub const PURGE_DELAY_MS: std::ffi::c_long = 10;

/// The peak resident set at which a run stops being frugal (1 GiB).
pub const FRUGAL_UNTIL_BYTES: u64 = 1 << 30;

/// Make the executable's allocator frugal until the process has grown to
/// [`FRUGAL_UNTIL_BYTES`]; main.rs calls this first, before any work. Output
/// never depends on it.
///
/// Frugal means two things:
/// - mimalloc's purge delay is [`PURGE_DELAY_MS`] instead of its 1,000 ms;
/// - on Linux, no transparent huge pages. mimalloc asks for them on its arenas
///   (`MADV_HUGEPAGE`), so each 2 MiB stretch a thread touches becomes resident
///   whole: on a small repository most of the resident set was such pages.
///
/// Measured on wave C with both settings for the whole run (8 workers, peak
/// RSS in MiB, extract / priming update / unchanged update): flask 115 / 136 /
/// 109 to 60 / 70 / 60, ripgrep 140 / 219 / 183 to 75 / 110 / 94, tokio 214 /
/// 320 / 317 to 137 / 260 / 220, prometheus 451 / 634 / 630 to 367 / 546 /
/// 551, for 3-22% more wall time. Fewer worker threads saved at most a few
/// MiB more there, at 10-80% more time, so the pool keeps its size.
///
/// Both cost time where they save little memory: a large repository reuses
/// what it frees, and its peak is live data that huge pages map with fewer
/// faults (Kubernetes with both for the whole run: 3,404 to 3,309 MiB, 20%
/// slower). So a thread waits for the process's peak resident set to reach
/// [`FRUGAL_UNTIL_BYTES`], then restores mimalloc's purge delay and allows huge
/// pages again (for what is faulted in from then on), and ends. Kubernetes
/// passes the limit while it parses.
///
/// A setting the environment makes (MIMALLOC_PURGE_DELAY, MIMALLOC_ALLOW_THP)
/// is left alone, so a run can still be compared or tuned without a rebuild.
/// Other systems than Linux keep mimalloc's defaults.
pub fn configure_allocator() {
    let frugal = Frugal::from_env();
    if !(frugal.purge || frugal.huge_pages) {
        return;
    }
    frugal.set(true);
    let _ = std::thread::Builder::new()
        .name("graphicle-frugal".into())
        .spawn(move || {
            // Quick checks first (a large repository passes the limit within
            // seconds), then backing off to one a second.
            let mut wait = std::time::Duration::from_millis(10);
            while crate::profile::peak_resident_bytes() < FRUGAL_UNTIL_BYTES {
                std::thread::sleep(wait);
                wait = (wait * 5 / 4).min(std::time::Duration::from_secs(1));
            }
            frugal.set(false);
        });
}

/// Which allocator settings a frugal run changes: those the environment does
/// not set.
#[derive(Clone, Copy)]
struct Frugal {
    purge: bool,
    huge_pages: bool,
    default_delay: std::ffi::c_long,
}

impl Frugal {
    /// Linux only: that is where it was measured, and where the peak
    /// resident set is read as a run goes.
    fn from_env() -> Self {
        let linux = cfg!(target_os = "linux");
        let unset = |var: &str| std::env::var_os(var).is_none();
        Self {
            purge: linux && unset("MIMALLOC_PURGE_DELAY"),
            huge_pages: linux && unset("MIMALLOC_ALLOW_THP"),
            default_delay: mi_option_get(MI_OPTION_PURGE_DELAY),
        }
    }

    fn set(self, frugal: bool) {
        if self.purge {
            let delay = if frugal {
                PURGE_DELAY_MS
            } else {
                self.default_delay
            };
            mi_option_set_default(MI_OPTION_PURGE_DELAY, delay);
        }
        if self.huge_pages {
            disable_huge_pages(frugal);
        }
    }
}

/// Turn this process's "no transparent huge pages" flag on or off. It covers
/// every mapping, mimalloc's arenas included, and child processes inherit it.
#[cfg(target_os = "linux")]
fn disable_huge_pages(disable: bool) {
    let (flag, unused): (nix::libc::c_ulong, nix::libc::c_ulong) = (disable.into(), 0);
    // SAFETY: PR_SET_THP_DISABLE only sets a flag of this process; it reads
    // and writes no memory of ours.
    unsafe { nix::libc::prctl(nix::libc::PR_SET_THP_DISABLE, flag, unused, unused, unused) };
}

#[cfg(not(target_os = "linux"))]
fn disable_huge_pages(_: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_input_order_for_any_worker_count() {
        let items = (0..1000).collect::<Vec<u64>>();
        for workers in [1, 2, 7, 64] {
            let out = map(&items, workers, |n| n * n);
            assert_eq!(out, items.iter().map(|n| n * n).collect::<Vec<_>>());
        }
        assert!(map(&Vec::<u8>::new(), 8, |b| *b).is_empty());
    }

    /// When the system refuses every thread, the work runs here instead of
    /// panicking: the pool, the parse-stack hop and the resolvers' map.
    #[test]
    fn work_runs_here_when_threads_are_refused() {
        struct Allow;
        impl Drop for Allow {
            fn drop(&mut self) {
                REFUSE_SPAWNS.with(|refuse| refuse.set(false));
            }
        }
        REFUSE_SPAWNS.with(|refuse| refuse.set(true));
        let _allow = Allow;
        let items = (0..1000).collect::<Vec<u64>>();
        let squares = items.iter().map(|n| n * n).collect::<Vec<_>>();
        assert_eq!(map(&items, 8, |n| n * n), squares);
        assert_eq!(pool(4, || 1), vec![1]);
        assert_eq!(with_parse_stack(|| 7), 7);
        assert!(try_with_parse_stack(|| 7).is_err());
        assert_eq!(
            crate::extractors::parse_cache::par_map(&items, |n| n * n),
            squares
        );
        let mut doubled = items.clone();
        crate::extractors::parse_cache::par_for_each_mut(&mut doubled, |n| *n *= 2);
        assert_eq!(doubled, items.iter().map(|n| n * 2).collect::<Vec<_>>());
    }

    /// `try_pool`: the workers that start run the whole queue; when none
    /// starts, the work runs here on a parse-stack thread, and off one the
    /// refusal comes back.
    #[test]
    fn try_pool_runs_with_the_threads_it_gets() {
        struct Unlimited;
        impl Drop for Unlimited {
            fn drop(&mut self) {
                SPAWNS_LEFT.with(|left| left.set(None));
            }
        }
        let _unlimited = Unlimited;
        let drain = |next: &AtomicUsize| {
            let mut seen = 0;
            while next.fetch_add(1, Ordering::Relaxed) < 100 {
                seen += 1;
            }
            seen
        };
        for (allowed, started) in [(1, 1), (2, 2), (8, 4)] {
            SPAWNS_LEFT.with(|left| left.set(Some(allowed)));
            let next = AtomicUsize::new(0);
            let counts = try_pool(4, || (on_parse_stack(), drain(&next))).unwrap();
            assert_eq!(counts.len(), started, "{allowed} threads allowed");
            assert!(counts.iter().all(|(parse, _)| *parse));
            assert_eq!(counts.iter().map(|(_, n)| n).sum::<usize>(), 100);
        }
        SPAWNS_LEFT.with(|left| left.set(Some(0)));
        assert!(!on_parse_stack());
        assert!(try_pool(4, || 1).is_err());
        assert_eq!(pool(4, || 1), vec![1]);
        std::thread::scope(|scope| {
            parse_builder()
                .spawn_scoped(scope, || {
                    mark_parse_stack();
                    SPAWNS_LEFT.with(|left| left.set(Some(0)));
                    assert_eq!(try_pool(4, on_parse_stack).unwrap(), vec![true]);
                })
                .unwrap()
                .join()
                .unwrap();
        });
    }

    /// Work moved to a parse thread sees the caller's scan roots and
    /// program name, and its panic resumes on the caller.
    #[test]
    fn the_parse_stack_hop_carries_the_callers_scope() {
        let dir = tempfile::tempdir().unwrap();
        let _markdown = crate::extractors::markdown::enter_scan_root(Some(dir.path()));
        let _engine = crate::extractors::engine::enter_scan_root(Some(dir.path()));
        let seen = with_parse_stack(|| {
            (
                on_parse_stack(),
                crate::extractors::markdown::active_scan_root(),
                crate::extractors::engine::active_scan_root(),
            )
        });
        let here = Some(dir.path().to_path_buf());
        assert_eq!(seen, (true, here.clone(), here));
        assert!(!on_parse_stack());
        let panicked =
            std::panic::catch_unwind(|| with_parse_stack(|| -> u8 { panic!("in the hop") }));
        assert!(panicked.is_err());
    }

    #[test]
    fn trim_runs_on_any_thread() {
        let freed = (0..10_000).map(|n| vec![n as u8; 64]).collect::<Vec<_>>();
        drop(freed);
        trim();
        std::thread::spawn(trim).join().unwrap();
        drop_later(vec![0u8; 1 << 20]);
    }

    #[test]
    fn allocator_options_are_mimallocs() {
        // mimalloc 3's default purge delay, 1,000 ms, identifies the option
        // number. Only this test changes allocator settings.
        if std::env::var_os("MIMALLOC_PURGE_DELAY").is_none() {
            assert_eq!(mi_option_get(MI_OPTION_PURGE_DELAY), 1000);
        }
        let frugal = Frugal::from_env();
        let delay = mi_option_get(MI_OPTION_PURGE_DELAY);
        #[cfg(target_os = "linux")]
        let huge_pages_off = || {
            let unused: nix::libc::c_ulong = 0;
            // SAFETY: PR_GET_THP_DISABLE only reads a flag of this process.
            unsafe {
                nix::libc::prctl(
                    nix::libc::PR_GET_THP_DISABLE,
                    unused,
                    unused,
                    unused,
                    unused,
                )
            }
        };
        for on in [true, false] {
            frugal.set(on);
            let expected = if frugal.purge && on {
                PURGE_DELAY_MS
            } else {
                delay
            };
            assert_eq!(mi_option_get(MI_OPTION_PURGE_DELAY), expected);
            #[cfg(target_os = "linux")]
            if frugal.huge_pages {
                assert_eq!(huge_pages_off(), i32::from(on));
            }
        }
    }
}
