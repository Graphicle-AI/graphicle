//! Exact bounded feature reuse, adapted from MemOS CachingEmbedder's scoped
//! reuse/deduplication design. Stores token features, not canonical memory.
//! Changes: explicit scope invalidation, byte admission, no background worker.
use crate::{Result, text};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Distinct words of one text with their counts, stored compactly: the words
/// sorted and concatenated, with end offsets and counts beside them. About a
/// fifth of the memory of a `BTreeMap<String, usize>`, so a warm process can
/// keep the features of a whole passage catalogue instead of recomputing them.
#[derive(Clone, Default)]
pub struct Words {
    text: Box<str>,
    ends: Box<[u32]>,
    counts: Box<[u32]>,
}

impl Words {
    fn from_counts(counts: BTreeMap<String, usize>) -> Self {
        let mut text = String::new();
        let mut ends = Vec::with_capacity(counts.len());
        let mut values = Vec::with_capacity(counts.len());
        for (word, n) in counts {
            text.push_str(&word);
            ends.push(text.len() as u32);
            values.push(n.min(u32::MAX as usize) as u32);
        }
        Self {
            text: text.into_boxed_str(),
            ends: ends.into_boxed_slice(),
            counts: values.into_boxed_slice(),
        }
    }
    fn word(&self, i: usize) -> &str {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.text[start..self.ends[i] as usize]
    }
    fn find(&self, word: &str) -> Option<usize> {
        let (mut low, mut high) = (0, self.ends.len());
        while low < high {
            let mid = (low + high) / 2;
            match self.word(mid).cmp(word) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }
    pub fn contains_key(&self, word: &str) -> bool {
        self.find(word).is_some()
    }
    /// How often `word` occurs (0 when it does not).
    pub fn get(&self, word: &str) -> usize {
        self.find(word).map_or(0, |i| self.counts[i] as usize)
    }
    /// Number of distinct words.
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|i| self.word(i))
    }
    /// The same counts with every word passed through `f`; words `f` maps
    /// together have their counts summed (stemming "plan", "plans", "planned").
    pub fn map(&self, mut f: impl FnMut(&str) -> String) -> Words {
        let mut counts = BTreeMap::new();
        for i in 0..self.len() {
            *counts.entry(f(self.word(i))).or_default() += self.counts[i] as usize;
        }
        Self::from_counts(counts)
    }
    /// Each distinct word with its count, in word order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, usize)> {
        (0..self.len()).map(|i| (self.word(i), self.counts[i] as usize))
    }
    /// Distinct words both texts contain (a merge of the two sorted lists).
    pub fn common(&self, other: &Words) -> usize {
        let (mut i, mut j, mut n) = (0, 0, 0);
        while i < self.len() && j < other.len() {
            match self.word(i).cmp(other.word(j)) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    n += 1;
                    i += 1;
                    j += 1;
                }
            }
        }
        n
    }
    fn bytes(&self) -> usize {
        self.text.len() + 8 * self.ends.len()
    }
}

#[derive(Clone)]
pub struct Features {
    pub words: Words,
    pub length: usize,
}

const SHARDS: usize = 64;

struct Entry<V> {
    value: Arc<V>,
    bytes: usize,
    tick: u64,
    at: Instant,
}

struct Shard<K, V> {
    entries: HashMap<Arc<K>, Entry<V>>,
    order: BTreeMap<u64, Arc<K>>,
    bytes: usize,
    tick: u64,
}

impl<K, V> Default for Shard<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            bytes: 0,
            tick: 0,
        }
    }
}

struct ShardedCache<K, V> {
    shards: [Mutex<Shard<K, V>>; SHARDS],
    entries: AtomicUsize,
    bytes: AtomicUsize,
    hits: AtomicU64,
    misses: AtomicU64,
    max_entries: usize,
    max_bytes: usize,
    unavailable: &'static str,
}

fn try_reserve_entry(counter: &AtomicUsize, max: usize) -> bool {
    let mut cur = counter.load(Ordering::Acquire);
    loop {
        if cur >= max {
            return false;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
}

fn try_reserve_bytes(counter: &AtomicUsize, add: usize, max: usize) -> bool {
    let mut cur = counter.load(Ordering::Acquire);
    loop {
        if cur.saturating_add(add) > max {
            return false;
        }
        match counter.compare_exchange_weak(cur, cur + add, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
}

impl<K: Eq + Hash, V> ShardedCache<K, V> {
    fn new(max_entries: usize, max_bytes: usize, unavailable: &'static str) -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(Shard::default())),
            entries: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            max_entries,
            max_bytes,
            unavailable,
        }
    }

    fn shard_index(&self, key: &K) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        (hasher.finish() as usize) & (SHARDS - 1)
    }

    fn remove_from_shard(&self, shard: &mut Shard<K, V>, key: &K) {
        if let Some(old) = shard.entries.remove(key) {
            shard.bytes = shard.bytes.saturating_sub(old.bytes);
            shard.order.remove(&old.tick);
            self.entries.fetch_sub(1, Ordering::AcqRel);
            self.bytes.fetch_sub(old.bytes, Ordering::AcqRel);
        }
    }

    fn evict_one_in_shard(&self, shard: &mut Shard<K, V>) -> bool {
        let Some((&oldest, key)) = shard.order.first_key_value() else {
            return false;
        };
        let evictable = shard
            .entries
            .get(key.as_ref())
            .is_none_or(|e| e.at.elapsed() >= PROTECT);
        if !evictable {
            return false;
        }
        if let Some(key) = shard.order.remove(&oldest)
            && let Some(entry) = shard.entries.remove(key.as_ref())
        {
            shard.bytes = shard.bytes.saturating_sub(entry.bytes);
            self.entries.fetch_sub(1, Ordering::AcqRel);
            self.bytes.fetch_sub(entry.bytes, Ordering::AcqRel);
        }
        true
    }

    fn needs_eviction(&self, bytes: usize) -> bool {
        self.entries.load(Ordering::Acquire) >= self.max_entries
            || self.bytes.load(Ordering::Acquire).saturating_add(bytes) > self.max_bytes
    }

    fn reserve_room(&self, bytes: usize) -> bool {
        if !try_reserve_entry(&self.entries, self.max_entries) {
            return false;
        }
        if !try_reserve_bytes(&self.bytes, bytes, self.max_bytes) {
            self.entries.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    fn lookup(&self, key: &K) -> Result<Option<Arc<V>>> {
        let idx = self.shard_index(key);
        let mut shard = self.shards[idx].lock().map_err(|_| self.unavailable)?;
        shard.tick += 1;
        let tick = shard.tick;
        if let Some(entry) = shard.entries.get_mut(key)
            && entry.at.elapsed() < TTL
        {
            let previous = entry.tick;
            entry.tick = tick;
            entry.at = Instant::now();
            let value = entry.value.clone();
            if let Some(arc_key) = shard.order.remove(&previous) {
                shard.order.insert(tick, arc_key);
            }
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(value));
        }
        self.remove_from_shard(&mut shard, key);
        self.misses.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }

    fn store(&self, key: K, value: Arc<V>, bytes: usize) -> Result<Arc<V>> {
        if bytes > self.max_bytes {
            return Ok(value);
        }
        let idx = self.shard_index(&key);
        let mut reserved = false;
        {
            let mut shard = self.shards[idx].lock().map_err(|_| self.unavailable)?;
            self.remove_from_shard(&mut shard, &key);
            while self.needs_eviction(bytes) {
                if !self.evict_one_in_shard(&mut shard) {
                    break;
                }
            }
            if self.reserve_room(bytes) {
                Self::insert_into_shard(&mut shard, key, value.clone(), bytes);
                return Ok(value);
            }
        }
        // Local shard is full of protected entries; probe other shards one at a
        // time (never holding two shard locks) to evict unprotected entries.
        for offset in 1..SHARDS {
            let probe = (idx + offset) & (SHARDS - 1);
            let mut shard = self.shards[probe].lock().map_err(|_| self.unavailable)?;
            while self.needs_eviction(bytes) {
                if !self.evict_one_in_shard(&mut shard) {
                    break;
                }
            }
            drop(shard);
            if self.reserve_room(bytes) {
                reserved = true;
                break;
            }
        }
        if !reserved {
            return Ok(value);
        }
        let mut shard = self.shards[idx].lock().map_err(|_| self.unavailable)?;
        self.remove_from_shard(&mut shard, &key);
        Self::insert_into_shard(&mut shard, key, value.clone(), bytes);
        Ok(value)
    }

    fn insert_into_shard(shard: &mut Shard<K, V>, key: K, value: Arc<V>, bytes: usize) {
        shard.tick += 1;
        let tick = shard.tick;
        let arc_key = Arc::new(key);
        shard.order.insert(tick, arc_key.clone());
        shard.entries.insert(
            arc_key,
            Entry {
                value,
                bytes,
                tick,
                at: Instant::now(),
            },
        );
        shard.bytes += bytes;
    }

    fn clear_matching(&self, matches: impl Fn(&K) -> bool) -> Result<()> {
        for mutex in &self.shards {
            let mut shard = mutex.lock().map_err(|_| self.unavailable)?;
            let mut removed_entries = 0usize;
            let mut removed_bytes = 0usize;
            shard.entries.retain(|k, v| {
                if matches(k.as_ref()) {
                    removed_entries += 1;
                    removed_bytes += v.bytes;
                    false
                } else {
                    true
                }
            });
            if removed_entries > 0 {
                shard.order.retain(|_, k| !matches(k.as_ref()));
                shard.bytes = shard.bytes.saturating_sub(removed_bytes);
                self.entries.fetch_sub(removed_entries, Ordering::AcqRel);
                self.bytes.fetch_sub(removed_bytes, Ordering::AcqRel);
            }
        }
        Ok(())
    }
}

type FeatureKey = (String, String);

fn cache() -> &'static ShardedCache<FeatureKey, Features> {
    static CACHE: OnceLock<ShardedCache<FeatureKey, Features>> = OnceLock::new();
    CACHE
        .get_or_init(|| ShardedCache::new(MAX_ENTRIES, MAX_BYTES, "Feature cache lock unavailable"))
}
/// Holds the features of the whole bounded recall catalogue (20,000 passages
/// of a few kilobytes plus reviewed memories) so repeated queries in one
/// process keep hitting instead of recomputing.
const MAX_BYTES: usize = 128 * 1024 * 1024;
// Match the largest ranked row set, with plain and stemmed features of each
// row. Byte caps remain authoritative; eviction uses the ordered tick index
// instead of scanning the entire cache.
const MAX_ENTRIES: usize = 2 * crate::retrieval::MAX_ROWS;
/// Entries unused this long are recomputed. Keys are content hashes, so an
/// entry is never stale; forgetting clears its repository scope at once.
const TTL: Duration = Duration::from_secs(1800);
/// A full cache never evicts an entry used this recently; the new value is
/// returned uncached instead. Plain LRU under repeated queries over a working
/// set even slightly larger than the cache evicts each entry just before its
/// next use and misses on every lookup; this keeps a stable part cached.
const PROTECT: Duration = Duration::from_secs(120);

pub fn features(scope: &str, content: &str) -> Result<Arc<Features>> {
    let digest = text::sha256(content.as_bytes());
    features_with_digest(scope, &digest, content)
}
fn features_with_digest(scope: &str, digest: &str, content: &str) -> Result<Arc<Features>> {
    let key = (scope.to_owned(), digest.to_owned());
    if let Some(value) = cache().lookup(&key)? {
        return Ok(value);
    }
    let computed = features_of(content);
    let bytes = computed.words.bytes() + 2 * key.0.len() + 2 * key.1.len() + 160;
    cache().store(key, Arc::new(computed), bytes)
}
/// The features [`features`] computes, without the cache: the word counts of
/// [`text::words`] and their number. A passage index reads each text once.
pub fn features_of(content: &str) -> Features {
    let mut counts = BTreeMap::new();
    let mut length = 0;
    for word in text::words(content) {
        *counts.entry(word).or_insert(0) += 1;
        length += 1;
    }
    Features {
        words: Words::from_counts(counts),
        length,
    }
}
/// The features [`stemmed_features`] computes, without the cache.
pub fn stemmed_of(content: &str, stemmer: &mut crate::stem::Stemmer) -> Features {
    let plain = features_of(content);
    Features {
        words: plain.words.map(|w| stemmer.stem(w)),
        length: plain.length,
    }
}
/// [`features`] with every word Porter-stemmed, cached beside the plain
/// features (`retrieval::rank` with `stem`). Lengths are unchanged.
pub fn stemmed_features(
    scope: &str,
    content: &str,
    stemmer: &mut crate::stem::Stemmer,
) -> Result<Arc<Features>> {
    let digest = text::sha256(content.as_bytes());
    let key = (scope.to_owned(), format!("{digest}:porter"));
    if let Some(value) = cache().lookup(&key)? {
        return Ok(value);
    }
    let plain = features_with_digest(scope, &digest, content)?;
    let words = plain.words.map(|w| stemmer.stem(w));
    let computed = Features {
        words,
        length: plain.length,
    };
    let bytes = computed.words.bytes() + 2 * key.0.len() + 2 * key.1.len() + 160;
    cache().store(key, Arc::new(computed), bytes)
}
pub fn clear(scope: &str) -> Result<()> {
    cache().clear_matching(|(s, _)| s == scope)?;
    layout_cache().clear_matching(|(s, _, _, _)| s == scope)?;
    Ok(())
}
pub fn stats() -> Result<Value> {
    let s = cache();
    let l = layout_cache();
    Ok(
        json!({"entries":s.entries.load(Ordering::Acquire),"bytes":s.bytes.load(Ordering::Acquire),"max_bytes":MAX_BYTES,"max_entries":MAX_ENTRIES,"hits":s.hits.load(Ordering::Relaxed),"misses":s.misses.load(Ordering::Relaxed),
        "layouts":{"entries":l.entries.load(Ordering::Acquire),"bytes":l.bytes.load(Ordering::Acquire),"max_bytes":LAYOUT_BYTES,"max_entries":LAYOUT_ENTRIES,"hits":l.hits.load(Ordering::Relaxed),"misses":l.misses.load(Ordering::Relaxed)},"persistent":false}),
    )
}

#[derive(Clone)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub end_line: usize,
}
type LayoutKey = (String, String, usize, usize);
const LAYOUT_BYTES: usize = 32 * 1024 * 1024;
/// Two chunk settings over the largest passage catalogue: every document
/// that fills `max_passages` has a layout, and jobs chunk with other settings.
const LAYOUT_ENTRIES: usize = 2 * crate::ingest::MAX_PASSAGES;
fn layout_cache() -> &'static ShardedCache<LayoutKey, Vec<Span>> {
    static CACHE: OnceLock<ShardedCache<LayoutKey, Vec<Span>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        ShardedCache::new(
            LAYOUT_ENTRIES,
            LAYOUT_BYTES,
            "Layout cache lock unavailable",
        )
    })
}
pub fn layout(
    scope: &str,
    sha: &str,
    characters: usize,
    tokens: usize,
    build: impl FnOnce() -> Result<Vec<Span>>,
) -> Result<Arc<Vec<Span>>> {
    let key = (scope.to_owned(), sha.to_owned(), characters, tokens);
    if let Some(value) = layout_cache().lookup(&key)? {
        return Ok(value);
    }
    // Built without the lock, so documents are laid out side by side
    // (`ingest::chunks`); a layout depends only on the content and settings.
    let value = Arc::new(build()?);
    let bytes = value.len() * std::mem::size_of::<Span>() + 2 * scope.len() + 2 * sha.len() + 384;
    layout_cache().store(key, value, bytes)
}

/// Most threads [`par_map`] uses, the caller's included. A command-line
/// process starts with empty caches, so each query lays out every document
/// and computes the features of every passage; both depend only on the
/// text, so they are computed side by side.
const MAX_THREADS: usize = 16;
/// Lists shorter than this are mapped on the calling thread.
const PARALLEL_FROM: usize = 64;

/// `f` over `items` in input order, on the calling thread and up to
/// [`MAX_THREADS`] - 1 scoped threads, each with its own `init()` state (a
/// stemmer, whose results do not depend on its memo). The result is what one
/// thread mapping the items in order would return; a panic in `f` is resumed
/// on the calling thread.
pub fn par_map<T: Sync, S, R: Send>(
    items: &[T],
    init: impl Fn() -> S + Sync,
    f: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS)
        .min(items.len() / (PARALLEL_FROM / 4).max(1));
    if items.len() < PARALLEL_FROM || threads < 2 {
        let mut state = init();
        return items.iter().map(|item| f(&mut state, item)).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut state = init();
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(item) = items.get(i) else {
                return done;
            };
            done.push((i, f(&mut state, item)));
        }
    };
    let parts: Vec<Vec<(usize, R)>> = std::thread::scope(|scope| {
        // The calling thread works too, so a thread the system refuses to
        // start only leaves its share to the others.
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut parts = vec![work()];
        for worker in workers {
            parts.push(
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        parts
    });
    let mut slots: Vec<Option<R>> = std::iter::repeat_with(|| None).take(items.len()).collect();
    for (i, value) in parts.into_iter().flatten() {
        slots[i] = Some(value);
    }
    slots
        .into_iter()
        .map(|value| value.expect("every item is mapped once"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::par_map;

    #[test]
    fn par_map_returns_the_ordered_map_with_per_thread_state() {
        let items: Vec<usize> = (0..5000).collect();
        let mapped = par_map(&items, Vec::new, |seen: &mut Vec<usize>, &i| {
            seen.push(i);
            (i * 7 % 13, seen.len() <= items.len())
        });
        let expected: Vec<_> = items.iter().map(|&i| (i * 7 % 13, true)).collect();
        assert_eq!(mapped, expected);
        // Short lists stay on the calling thread with one state.
        let short = par_map(&items[..10], Vec::new, |seen: &mut Vec<usize>, &i| {
            seen.push(i);
            seen.len()
        });
        assert_eq!(short, (1..=10).collect::<Vec<_>>());
    }

    #[test]
    #[should_panic(expected = "item 4000")]
    fn par_map_resumes_a_worker_panic() {
        let items: Vec<usize> = (0..5000).collect();
        par_map(&items, || (), |_, &i| assert_ne!(i, 4000, "item {i}"));
    }
}
