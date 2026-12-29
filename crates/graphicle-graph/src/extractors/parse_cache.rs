// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! Run-scoped cache of raw source bytes and parsed syntax trees.
//!
//! Extraction reads and parses each source file several times: once per file
//! in the per-file stage, again for rationale comments, and again for every
//! cross-file resolution pass in `assemble`. While an extraction run is active
//! this cache serves repeat reads and repeat parses of the same path, bounded
//! by byte budgets so large repositories never accumulate every tree. Trees
//! are only retained while the run is sequential: a parallel run re-parses on
//! demand across its workers instead (see [`set_workers`]), which keeps the
//! resident set bounded by the trees in flight rather than by the corpus.
//! Within one file's extraction, the extractor hands its tree to the file's
//! rationale pass on the same thread ([`hand_off`]) instead of it parsing again.
//! Outside a run every call falls through to the filesystem, so nothing can go
//! stale across `watch` iterations or ad-hoc single-file extraction.
//! Runs that overlap in one process (parallel callers of the library, a
//! resident server, a test binary) share the cache, so every run begins a new
//! generation, and generations never repeat: an entry records the generation
//! taken before its bytes were read, an entry from an earlier generation is
//! served only after its file's current bytes are compared with it, and facts
//! from an earlier generation are not served at all. A run thus never sees a
//! file's contents from before it began.
use super::engine_parser::Parsed;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};
use tree_sitter::Language;

/// Shared raw file contents.
pub type Source = Arc<[u8]>;
/// Shared parse result; `Parsed` is immutable once built.
pub type Tree = Arc<Parsed>;

/// Total raw bytes retained across cached sources.
const SOURCE_BUDGET: usize = 64 << 20;
/// Total source bytes whose trees are retained by a sequential run (trees cost
/// several times their source size, so this is deliberately smaller).
const TREE_BUDGET: usize = 16 << 20;

#[derive(Default)]
struct Cache {
    /// Number of extraction runs currently in progress; the cache serves
    /// requests while this is non-zero.
    active: usize,
    /// Worker threads the cross-file resolvers may use for per-file work
    /// while a run is active; 1 (the default) keeps them sequential.
    workers: usize,
    /// Bumped whenever a run begins and never reset, so a value taken before
    /// a read names a moment no later than the read. Every entry records the
    /// generation taken before its bytes were read from disk; only an entry
    /// of the current generation is served without comparing bytes.
    generation: u64,
    /// The generation in which entries of earlier generations were last
    /// dropped to make room (see [`Cache::make_room`]).
    pruned: u64,
    source_bytes: usize,
    /// Decoded source bytes of the retained trees (`Parsed::source`).
    tree_bytes: usize,
    sources: HashMap<PathBuf, (Source, u64)>,
    trees: HashMap<&'static str, HashMap<PathBuf, (Tree, u64)>>,
    /// Facts one pass derived from a file's tree for a later pass of the
    /// same run (see [`keep_facts`]), by kind and path. Every entry is of
    /// the current generation: the map is emptied when a run begins.
    facts: HashMap<(&'static str, PathBuf), (Facts, u64)>,
}

impl Cache {
    /// Once per generation, when a budget is full, drop the sources and trees
    /// read in earlier generations (they are only served after a comparison
    /// with the file's current bytes), so a newer run can still cache.
    fn make_room(&mut self) {
        if self.pruned == self.generation {
            return;
        }
        let current = self.generation;
        self.pruned = current;
        self.sources
            .retain(|_, (_, generation)| *generation == current);
        self.source_bytes = self.sources.values().map(|(s, _)| s.len()).sum();
        for trees in self.trees.values_mut() {
            trees.retain(|_, (_, generation)| *generation == current);
        }
        self.tree_bytes = self
            .trees
            .values()
            .flat_map(|m| m.values())
            .map(|(t, _)| t.source.len())
            .sum();
    }
}

/// A later pass's facts about one file (see [`keep_facts`]).
pub type Facts = Box<dyn std::any::Any + Send>;

thread_local! {
    /// The tree this thread's extractor just built, for the same file's next
    /// parse under the same grammar on this thread (see [`hand_off`]), with
    /// the generation taken before its bytes were read.
    static HANDOFF: std::cell::RefCell<Option<(PathBuf, &'static str, Tree, u64)>> =
        const { std::cell::RefCell::new(None) };
    /// [`HandoffScope`]s open on this thread.
    static HANDOFF_SCOPES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Keep `parsed`, the tree an extractor built from `path`'s own bytes under
/// `tag`'s grammar, for the next [`parse`] of that path and grammar on this
/// thread: the file's rationale pass then walks it instead of parsing again.
/// `generation` is [`generation`] taken before the bytes were read. Only one
/// tree is kept per thread, and only within a [`HandoffScope`]: outside one
/// nothing is kept, so no tree outlives the file it came from.
pub fn hand_off(path: &Path, tag: &'static str, parsed: Tree, generation: u64) {
    if HANDOFF_SCOPES.with(|scopes| scopes.get()) == 0 {
        return;
    }
    HANDOFF.with(|slot| *slot.borrow_mut() = Some((path.to_path_buf(), tag, parsed, generation)));
}

/// One file's extraction: a tree handed off inside it is dropped when it ends
/// (including by panic), so nothing outlives the file it came from.
pub struct HandoffScope(());

impl HandoffScope {
    pub fn begin() -> Self {
        HANDOFF.with(|slot| slot.borrow_mut().take());
        HANDOFF_SCOPES.with(|scopes| scopes.set(scopes.get() + 1));
        HandoffScope(())
    }
}

impl Drop for HandoffScope {
    fn drop(&mut self) {
        HANDOFF.with(|slot| slot.borrow_mut().take());
        HANDOFF_SCOPES.with(|scopes| scopes.set(scopes.get().saturating_sub(1)));
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn lock() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Guard that keeps the cache active for one extraction run and clears it when
/// the last overlapping run ends, including on early return or panic.
pub struct RunScope(());

impl RunScope {
    pub fn begin() -> Self {
        let mut cache = lock();
        if cache.active == 0 {
            let generation = cache.generation;
            *cache = Cache {
                generation,
                ..Cache::default()
            };
        }
        // Files may have changed since anything cached so far was read.
        cache.generation += 1;
        // Facts of an earlier generation are never served; drop them now.
        let facts = std::mem::take(&mut cache.facts);
        cache.active += 1;
        drop(cache);
        drop(facts);
        RunScope(())
    }
}

impl Drop for RunScope {
    fn drop(&mut self) {
        let mut cache = lock();
        cache.active = cache.active.saturating_sub(1);
        if cache.active == 0 {
            // Releasing a corpus worth of trees is slow; the cache is reset
            // immediately and the old contents are freed off the caller's thread.
            // (A failed spawn drops the closure, freeing them inline instead.)
            // The generation carries on, so a read that began before this
            // moment can never pass for one of a later run.
            let generation = cache.generation;
            let retired = std::mem::replace(
                &mut *cache,
                Cache {
                    generation,
                    ..Cache::default()
                },
            );
            drop(cache);
            crate::par::drop_later(retired);
        }
    }
}

fn active(cache: &Cache) -> bool {
    cache.active > 0
}

/// Whether an extraction [`RunScope`] is currently active.
pub fn is_active() -> bool {
    active(&lock())
}

/// The cache's current generation. Take it before reading the bytes that
/// facts are derived from and pass it to [`keep_facts`] (or [`hand_off`]).
pub fn generation() -> u64 {
    lock().generation
}

/// An error for a path [`crate::fsutil::may_follow`] refuses: a file on
/// another machine that a scanned file names, or a symbolic link to one, is
/// not read.
pub fn refuse_remote(path: &Path) -> io::Result<()> {
    if crate::fsutil::may_follow(path) {
        Ok(())
    } else {
        Err(crate::fsutil::refused())
    }
}

const MAX_PARSE_CACHE_READ_BYTES: u64 = 128 << 20;

fn read_checked_local(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    let _ = bytes.try_reserve_exact(
        usize::try_from(meta.len().min(MAX_PARSE_CACHE_READ_BYTES)).unwrap_or(0),
    );
    file.take(MAX_PARSE_CACHE_READ_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PARSE_CACHE_READ_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "source file exceeds maximum read budget",
        ));
    }
    Ok(bytes)
}

/// Read a file, serving repeat reads from the run cache when one is active.
pub fn read(path: &Path) -> io::Result<Source> {
    refuse_remote(path)?;
    crate::inputs::content(path);
    let (earlier, current) = {
        let cache = lock();
        if !active(&cache) {
            drop(cache);
            return read_checked_local(path).map(Source::from);
        }
        let current = cache.generation;
        match cache.sources.get(path) {
            Some((source, generation)) if *generation == current => {
                return Ok(source.clone());
            }
            Some((source, _)) => (Some(source.clone()), current),
            None => (None, current),
        }
    };
    match read_checked_local(path) {
        Ok(bytes) => Ok(store_source(path, earlier, bytes, current)),
        Err(e) => {
            // The file is gone or unreadable now: an earlier generation's
            // copy is of no further use.
            let mut cache = lock();
            if cache
                .sources
                .get(path)
                .is_some_and(|(_, kept)| *kept < current)
                && let Some((stale, _)) = cache.sources.remove(path)
            {
                cache.source_bytes = cache.source_bytes.saturating_sub(stale.len());
            }
            Err(e)
        }
    }
}

/// Record `bytes`, read from `path` after generation `current` began
/// (`earlier` is the copy an earlier generation cached, if any), and return
/// the shared copy to serve.
fn store_source(path: &Path, earlier: Option<Source>, bytes: Vec<u8>, current: u64) -> Source {
    let mut cache = lock();
    if let Some(earlier) = earlier
        && *earlier == *bytes
    {
        // Unchanged since an earlier generation read it: current as of the
        // generation taken before this read, never a later one.
        if let Some(entry) = cache.sources.get_mut(path)
            && Arc::ptr_eq(&entry.0, &earlier)
        {
            entry.1 = entry.1.max(current);
        }
        return earlier;
    }
    let source = Source::from(bytes);
    match cache.sources.get(path).map(|(_, kept)| *kept > current) {
        // A newer generation's read is cached: it stays.
        Some(true) => return source,
        Some(false) => {
            if let Some((stale, _)) = cache.sources.remove(path) {
                cache.source_bytes = cache.source_bytes.saturating_sub(stale.len());
            }
        }
        None => {}
    }
    if !active(&cache) {
        return source;
    }
    if cache.source_bytes + source.len() > SOURCE_BUDGET {
        cache.make_room();
    }
    if cache.source_bytes + source.len() <= SOURCE_BUDGET {
        cache.source_bytes += source.len();
        cache
            .sources
            .insert(path.to_path_buf(), (source.clone(), current));
    }
    source
}

/// Parse `path` with `language`, serving repeat parses from the run cache.
/// `tag` names the grammar so one path may be cached under several grammars.
pub fn parse(path: &Path, tag: &'static str, language: Language) -> Option<Tree> {
    let handed = HANDOFF.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_ref() {
            Some((p, t, _, _)) if *t == tag && p == path => slot
                .take()
                .map(|(_, _, tree, generation)| (tree, generation)),
            _ => None,
        }
    });
    if let Some((tree, generation)) = handed
        && generation == lock().generation
    {
        return Some(tree);
    }
    // One look at the cache for both the tree and the bytes: every parse
    // of a parallel pass comes through here.
    let (tree, source, retains, current) = {
        let cache = lock();
        let current = cache.generation;
        let tree = cache.trees.get(tag).and_then(|m| m.get(path)).cloned();
        if let Some((tree, generation)) = &tree
            && *generation == current
        {
            return Some(tree.clone());
        }
        let source = cache
            .sources
            .get(path)
            .filter(|(_, generation)| *generation == current)
            .map(|(source, _)| source.clone());
        (
            tree.map(|(tree, _)| tree),
            source,
            active(&cache) && cache.workers <= 1,
            current,
        )
    };
    // A tree from an earlier generation is checked against the file's
    // current bytes (`read` compares them with the cached copy, if any).
    // Either way the bytes were read after generation `current` began.
    let source = match source {
        Some(source) => source,
        None => read(path).ok()?,
    };
    // Every upstream parse site reads through `_read_source_bytes`, so a tree
    // is built from the decoded source (the same bytes for valid UTF-8).
    let decoded = super::base::decode_source(&source).0.into_owned();
    let earlier_tree = tree.is_some();
    if let Some(tree) = tree
        && tree.source == decoded
    {
        let mut cache = lock();
        if let Some(entry) = cache.trees.get_mut(tag).and_then(|m| m.get_mut(path))
            && Arc::ptr_eq(&entry.0, &tree)
        {
            entry.1 = entry.1.max(current);
        }
        return Some(tree);
    }
    let parsed = match parse_bytes_checked(language, decoded) {
        Ok(parsed) => Some(Tree::new(parsed)),
        Err(depth) => {
            if let Some(depth) = depth {
                super::base::note_too_deep(Some(path), depth);
            }
            None
        }
    };
    if !retains && !earlier_tree {
        return parsed;
    }
    store_tree(path, tag, parsed, retains, current)
}

/// Record `parsed`, built from `path`'s bytes read after generation `current`
/// began (`None` when they did not parse), in place of an earlier
/// generation's tree; it is retained when `retains`.
fn store_tree(
    path: &Path,
    tag: &'static str,
    parsed: Option<Tree>,
    retains: bool,
    current: u64,
) -> Option<Tree> {
    let mut cache = lock();
    match cache
        .trees
        .get(tag)
        .and_then(|m| m.get(path))
        .map(|(_, kept)| *kept > current)
    {
        // A newer generation's tree is cached: it stays.
        Some(true) => return parsed,
        Some(false) => {
            if let Some((stale, _)) = cache.trees.get_mut(tag).and_then(|m| m.remove(path)) {
                cache.tree_bytes = cache.tree_bytes.saturating_sub(stale.source.len());
            }
        }
        None => {}
    }
    let parsed = parsed?;
    if !retains || !active(&cache) || cache.workers > 1 {
        return Some(parsed);
    }
    // Accounted by the bytes the tree holds, as they are released.
    let size = parsed.source.len();
    if cache.tree_bytes + size > TREE_BUDGET {
        cache.make_room();
    }
    if cache.tree_bytes + size <= TREE_BUDGET {
        cache.tree_bytes += size;
        cache
            .trees
            .entry(tag)
            .or_default()
            .insert(path.to_path_buf(), (parsed.clone(), current));
    }
    Some(parsed)
}

/// Keep `facts` a pass derived from `path`'s tree for a later pass of the
/// current run that would otherwise parse the file again; they are dropped
/// with the run. `generation` is [`generation`] taken before the bytes the
/// facts describe were read (or before the facts they came from were
/// taken): facts from before a run began are not kept, since that run must
/// not see them. Outside a run nothing is kept.
pub fn keep_facts(kind: &'static str, path: &Path, facts: Facts, generation: u64) {
    let mut cache = lock();
    if active(&cache) && generation == cache.generation {
        let replaced = cache
            .facts
            .insert((kind, path.to_path_buf()), (facts, generation));
        drop(cache);
        drop(replaced);
    }
}

/// Take the facts [`keep_facts`] kept for `path`, if any; the caller derives
/// them again otherwise.
pub fn take_facts(kind: &'static str, path: &Path) -> Option<Facts> {
    let mut cache = lock();
    if cache.facts.is_empty() {
        return None;
    }
    let generation = cache.generation;
    cache
        .facts
        .remove(&(kind, path.to_path_buf()))
        .filter(|(_, kept)| *kept == generation)
        .map(|(facts, _)| facts)
}

/// A copy of the facts [`keep_facts`] kept for `path`, which stay kept for a
/// later pass that takes them.
pub fn kept_clone<T: Clone + 'static>(kind: &'static str, path: &Path) -> Option<T> {
    let cache = lock();
    let (facts, kept) = cache.facts.get(&(kind, path.to_path_buf()))?;
    if *kept != cache.generation {
        return None;
    }
    facts.downcast_ref::<T>().cloned()
}

/// Allow the cross-file resolvers to spread per-file work over `workers`
/// threads for the duration of the current run. With more than one worker the
/// run stops retaining trees: every pass parses on demand in parallel and
/// frees each tree as soon as its walk is done.
pub fn set_workers(workers: usize) {
    let mut cache = lock();
    if active(&cache) {
        cache.workers = workers.max(1);
    }
}

/// Apply `f` to every item, in parallel when the current run allows it (on
/// [`crate::par::PARSE_STACK`] workers), and return the results in item
/// order. Sequential, on the caller's thread, when no run is active,
/// `workers` is 1 or the input is small: a caller that walks syntax trees
/// runs on a parse-stack thread itself (see `extract::assemble_records`).
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let workers = lock().workers.clamp(1, items.len().max(1));
    if workers == 1 || items.len() < 8 {
        return items.iter().map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots = Mutex::new(Vec::with_capacity(items.len()));
    crate::par::pool(workers, || {
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(item) = items.get(i) else {
                break;
            };
            let out = f(item);
            slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((i, out));
        }
    });
    let mut slots = slots.into_inner().unwrap_or_else(|e| e.into_inner());
    slots.sort_by_key(|(i, _)| *i);
    slots.into_iter().map(|(_, out)| out).collect()
}

/// Apply `f` to every item in place, the slice split into parts that the
/// workers the current run allows take in turn; sequential on the caller's
/// thread under the same conditions as [`par_map`].
pub fn par_for_each_mut<T: Send>(items: &mut [T], f: impl Fn(&mut T) + Sync) {
    let workers = lock().workers.clamp(1, items.len().max(1));
    if workers == 1 || items.len() < 8 {
        items.iter_mut().for_each(f);
        return;
    }
    let chunk = items.len().div_ceil(workers);
    let parts = Mutex::new(items.chunks_mut(chunk));
    crate::par::pool(workers, || {
        loop {
            let part = parts.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some(part) = part else {
                break;
            };
            part.iter_mut().for_each(&f);
        }
    });
}

/// Whether an extraction run is in progress (so [`keep_facts`] keeps).
pub fn run_active() -> bool {
    active(&lock())
}

/// Worker threads the current run allows for per-file work (1 outside a run).
pub fn workers() -> usize {
    let cache = lock();
    if active(&cache) {
        cache.workers.max(1)
    } else {
        1
    }
}

/// `path` parsed with `language` whatever its depth, without the cache: for
/// a walker that bounds its own recursion (the precise Python builder) when
/// [`parse`] refused the tree for its depth.
pub fn parse_any_depth(path: &Path, language: Language) -> Option<Tree> {
    let source = read(path).ok()?;
    let decoded = super::base::decode_source(&source).0.into_owned();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).ok()?;
    let tree = super::base::parse(&mut parser, &decoded)?;
    Some(Tree::new(Parsed {
        tree,
        source: decoded,
    }))
}

/// Parse already-loaded bytes without touching the cache; `None` also for
/// a tree deeper than [`super::base::MAX_TREE_DEPTH`].
pub fn parse_bytes(language: Language, source: Vec<u8>) -> Option<Parsed> {
    parse_bytes_checked(language, source).ok()
}

/// [`parse_bytes`], telling a tree refused for its depth (`Err(Some(depth))`)
/// from one that did not parse (`Err(None)`).
fn parse_bytes_checked(
    language: Language,
    source: Vec<u8>,
) -> std::result::Result<Parsed, Option<usize>> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).map_err(|_| None)?;
    let tree = super::base::parse(&mut parser, &source).ok_or(None)?;
    if let Some(depth) = super::base::too_deep(&tree) {
        return Err(Some(depth));
    }
    Ok(Parsed { tree, source })
}

/// The cache is process-wide, so unit tests that depend on it being inactive
/// or freshly active must not overlap with each other or with tests that run
/// a whole [`crate::extract::extract`] (which opens a [`RunScope`]).
#[cfg(test)]
static TEST_SERIAL: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn test_serial() -> MutexGuard<'static, ()> {
    TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serial() -> MutexGuard<'static, ()> {
        test_serial()
    }

    #[test]
    fn inactive_cache_reads_fresh_bytes() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        assert_eq!(&*read(&file).unwrap(), b"x = 1\n");
        std::fs::write(&file, b"x = 2\n").unwrap();
        assert_eq!(&*read(&file).unwrap(), b"x = 2\n");
    }

    #[test]
    fn active_run_shares_sources_and_trees_then_clears() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"def f():\n    pass\n").unwrap();
        {
            let _run = RunScope::begin();
            let first = read(&file).unwrap();
            let second = read(&file).unwrap();
            assert!(Arc::ptr_eq(&first, &second));
            let python = || tree_sitter_python::LANGUAGE.into();
            let t1 = parse(&file, "python", python()).unwrap();
            let t2 = parse(&file, "python", python()).unwrap();
            assert!(Arc::ptr_eq(&t1, &t2));
            assert_eq!(t1.tree.root_node().kind(), "module");
        }
        std::fs::write(&file, b"y = 3\n").unwrap();
        assert_eq!(&*read(&file).unwrap(), b"y = 3\n");
        let fresh = parse(&file, "python", tree_sitter_python::LANGUAGE.into()).unwrap();
        assert_eq!(fresh.source.as_slice(), b"y = 3\n");
    }

    #[test]
    fn overlapping_runs_keep_the_cache_until_the_last_one_ends() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        let first = read(&file).unwrap();
        {
            let _inner = RunScope::begin();
            assert!(Arc::ptr_eq(&first, &read(&file).unwrap()));
        }
        assert!(Arc::ptr_eq(&first, &read(&file).unwrap()));
        drop(outer);
        assert!(!active(&lock()));
        assert!(lock().sources.is_empty());
    }

    /// A run that begins while another is active sees the bytes a file holds
    /// when it reads it, not a copy the active run cached before the file was
    /// rewritten (same size here, so no size or time check could tell).
    #[test]
    fn a_run_that_overlaps_another_never_sees_bytes_from_before_it_began() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let python = || -> Language { tree_sitter_python::LANGUAGE.into() };
        let outer = RunScope::begin();
        assert_eq!(&*read(&file).unwrap(), b"x = 1\n");
        let old_tree = parse(&file, "python", python()).unwrap();
        keep_facts("test", &file, Box::new(1u8), generation());
        std::fs::write(&file, b"y = 2\n").unwrap();
        {
            let _inner = RunScope::begin();
            assert!(kept_clone::<u8>("test", &file).is_none());
            assert!(take_facts("test", &file).is_none());
            let tree = parse(&file, "python", python()).unwrap();
            assert!(!Arc::ptr_eq(&old_tree, &tree));
            assert_eq!(tree.source.as_slice(), b"y = 2\n");
            let source = read(&file).unwrap();
            assert_eq!(&*source, b"y = 2\n");
            // Read again in this generation: the cached copy is served.
            assert!(Arc::ptr_eq(&source, &read(&file).unwrap()));
            assert!(Arc::ptr_eq(
                &tree,
                &parse(&file, "python", python()).unwrap()
            ));
            keep_facts("test", &file, Box::new(2u8), generation());
            assert_eq!(kept_clone::<u8>("test", &file), Some(2));
        }
        assert_eq!(&*read(&file).unwrap(), b"y = 2\n");
        drop(outer);
        assert!(lock().sources.is_empty());
    }

    #[test]
    fn a_handed_off_tree_serves_the_next_parse_on_its_thread_only() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        let bytes = b"import os\n\ndef f(x):\n    return os.path.join(x)\n";
        std::fs::write(&file, bytes).unwrap();
        let python = || -> Language { tree_sitter_python::LANGUAGE.into() };
        let _run = RunScope::begin();
        set_workers(8);
        let fresh = parse(&file, "python", python()).unwrap();
        {
            let _scope = HandoffScope::begin();
            let handed = Tree::new(parse_bytes(python(), bytes.to_vec()).unwrap());
            hand_off(&file, "python", handed.clone(), generation());
            // Another grammar or another thread does not take it.
            assert!(!Arc::ptr_eq(
                &handed,
                &parse(&file, "javascript", tree_sitter_javascript::LANGUAGE.into()).unwrap()
            ));
            let other = std::thread::scope(|s| {
                s.spawn(|| parse(&file, "python", python()).unwrap())
                    .join()
                    .unwrap()
            });
            assert!(!Arc::ptr_eq(&handed, &other));
            // The file's next parse on this thread walks it, once.
            let served = parse(&file, "python", python()).unwrap();
            assert!(Arc::ptr_eq(&handed, &served));
            assert_eq!(
                served.tree.root_node().to_sexp(),
                fresh.tree.root_node().to_sexp()
            );
            assert!(!Arc::ptr_eq(
                &handed,
                &parse(&file, "python", python()).unwrap()
            ));
            hand_off(&file, "python", handed.clone(), generation());
        }
        // The scope drops an unused hand-off.
        assert!(HANDOFF.with(|slot| slot.borrow().is_none()));
    }

    fn python() -> Language {
        tree_sitter_python::LANGUAGE.into()
    }

    /// A read that began before another run did and finishes after it began
    /// keeps the generation it began in: the newer run reads the file again,
    /// and a late copy never replaces the newer run's.
    #[test]
    fn a_read_that_finishes_after_a_newer_run_began_is_not_served_to_it() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        let began = generation();
        let old = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"y = 2\n").unwrap();
        {
            let _inner = RunScope::begin();
            let late = store_source(&file, None, old.clone(), began);
            assert_eq!(&*late, b"x = 1\n");
            let newer = read(&file).unwrap();
            assert_eq!(&*newer, b"y = 2\n");
            store_source(&file, None, old, began);
            assert!(Arc::ptr_eq(&newer, &read(&file).unwrap()));
        }
        drop(outer);
    }

    /// An earlier generation's copy found unchanged is current only as of
    /// the generation taken before that read, not a run that began later.
    #[test]
    fn an_unchanged_copy_is_not_promoted_past_its_read() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        let first = read(&file).unwrap();
        let middle = RunScope::begin();
        let began = generation();
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"y = 2\n").unwrap();
        {
            let _inner = RunScope::begin();
            assert!(Arc::ptr_eq(
                &first,
                &store_source(&file, Some(first.clone()), bytes, began)
            ));
            assert_eq!(&*read(&file).unwrap(), b"y = 2\n");
        }
        drop(middle);
        drop(outer);
    }

    /// The same for trees: one built from bytes read before a newer run
    /// began is not served to it and never replaces its tree.
    #[test]
    fn a_tree_built_before_a_newer_run_began_is_not_served_to_it() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        let began = generation();
        let old = Tree::new(parse_bytes(python(), b"x = 1\n".to_vec()).unwrap());
        std::fs::write(&file, b"y = 2\n").unwrap();
        {
            let _inner = RunScope::begin();
            store_tree(&file, "python", Some(old.clone()), true, began);
            let newer = parse(&file, "python", python()).unwrap();
            assert_eq!(newer.source.as_slice(), b"y = 2\n");
            store_tree(&file, "python", Some(old.clone()), true, began);
            assert!(Arc::ptr_eq(
                &newer,
                &parse(&file, "python", python()).unwrap()
            ));
        }
        drop(outer);
    }

    /// Facts derived from bytes read before a run began are not kept for
    /// it, and a run's beginning drops every earlier generation's facts.
    #[test]
    fn facts_from_before_a_run_began_are_not_served_to_it() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        let began = generation();
        keep_facts("test", &file, Box::new(1u8), began);
        assert_eq!(kept_clone::<u8>("test", &file), Some(1));
        {
            let _inner = RunScope::begin();
            assert!(lock().facts.is_empty());
            keep_facts("test", &file, Box::new(2u8), began);
            assert!(kept_clone::<u8>("test", &file).is_none());
            assert!(take_facts("test", &file).is_none());
        }
        drop(outer);
    }

    /// A tree handed off outside a file's extraction is not kept, and one
    /// handed off before a run began is not served to that run.
    #[test]
    fn a_hand_off_outside_its_scope_or_generation_is_not_served() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let handed = Tree::new(parse_bytes(python(), b"x = 1\n".to_vec()).unwrap());
        hand_off(&file, "python", handed.clone(), generation());
        assert!(HANDOFF.with(|slot| slot.borrow().is_none()));
        let _scope = HandoffScope::begin();
        hand_off(&file, "python", handed.clone(), generation());
        std::fs::write(&file, b"y = 2\n").unwrap();
        let _run = RunScope::begin();
        let tree = parse(&file, "python", python()).unwrap();
        assert!(!Arc::ptr_eq(&handed, &tree));
        assert_eq!(tree.source.as_slice(), b"y = 2\n");
    }

    /// Generations never repeat, so a read that began during a run that
    /// has since ended cannot pass for one of the next run.
    #[test]
    fn generations_carry_on_across_runs() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let first = RunScope::begin();
        let began = generation();
        let old = std::fs::read(&file).unwrap();
        drop(first);
        std::fs::write(&file, b"y = 2\n").unwrap();
        let _second = RunScope::begin();
        assert!(generation() > began);
        store_source(&file, None, old, began);
        assert_eq!(&*read(&file).unwrap(), b"y = 2\n");
    }

    /// Trees are accounted by the decoded bytes they hold, on the way in
    /// and on the way out (a cp1252 file decodes to more bytes).
    #[test]
    fn tree_bytes_count_the_decoded_source() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        let raw: &[u8] = b"x = '\x93q\x94'\n";
        std::fs::write(&file, raw).unwrap();
        let outer = RunScope::begin();
        let tree = parse(&file, "python", python()).unwrap();
        assert!(tree.source.len() > raw.len());
        assert_eq!(lock().tree_bytes, tree.source.len());
        std::fs::write(&file, b"y = '\x93\x93q\x94\x94'\n").unwrap();
        {
            let _inner = RunScope::begin();
            let newer = parse(&file, "python", python()).unwrap();
            assert_eq!(lock().tree_bytes, newer.source.len());
        }
        drop(outer);
    }

    /// A file that cannot be read any more releases an earlier
    /// generation's copy.
    #[test]
    fn an_unreadable_file_releases_its_earlier_copy() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.py");
        std::fs::write(&file, b"x = 1\n").unwrap();
        let outer = RunScope::begin();
        read(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        {
            let _inner = RunScope::begin();
            assert!(read(&file).is_err());
            assert!(!lock().sources.contains_key(&file));
        }
        drop(outer);
    }

    /// When the budget is full of an earlier generation's copies, a newer
    /// run's reads are still cached.
    #[test]
    fn a_full_budget_makes_room_for_a_newer_run() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        let size = SOURCE_BUDGET / 2 + 1;
        std::fs::write(&a, vec![b'a'; size]).unwrap();
        std::fs::write(&b, vec![b'b'; size]).unwrap();
        let outer = RunScope::begin();
        read(&a).unwrap();
        assert!(lock().sources.contains_key(&a));
        {
            let _inner = RunScope::begin();
            let first = read(&b).unwrap();
            assert!(Arc::ptr_eq(&first, &read(&b).unwrap()));
            assert!(!lock().sources.contains_key(&a));
            assert_eq!(lock().source_bytes, size);
        }
        drop(outer);
    }
}
