//! Opt-in passage-embedding cache shared between stores.
//!
//! `GRAPHICLE_EMBEDDING_CACHE` names a SQLite file that maps
//! `(model key, SHA-256 of the embedded text)` to the vector the model
//! returned. A store that embeds a passage another store already embedded
//! with the same model reuses the vector instead of calling the model again.
//! Vectors are kept as little-endian `f64`, so a hit is bit-identical to the
//! model's answer.
//!
//! The key is [`crate::model::key`], which covers the provider, the model and,
//! for local models, the manifest fingerprint, so a changed model or prefix
//! never matches an old entry. Remote providers are assumed to serve fixed
//! weights for a model name. Share one file only within one trust domain: a
//! hit reveals that the same text was embedded before. A memory namespace's
//! memory passages have their own key space, per workspace and namespace
//! ([`Cache::get_in`]), so no namespace learns from a hit what another
//! embedded, also when two workspaces, or two stores sharing the file, use the
//! same namespace name. Deleting a namespace deletes its key space
//! ([`forget_namespace`]), and forgetting a source deletes the entries of its
//! texts ([`forget_texts`]).
use crate::db::{Connection, OptionalExtension, params, types::ValueRef};
use crate::memory_scope::MemoryScope;
use crate::platform::CanonicalExt;
use crate::{Error, Result};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

pub const ENV: &str = "GRAPHICLE_EMBEDDING_CACHE";

pub struct Cache {
    // Field order matters: SQLite must close before the last permission guard.
    db: Connection,
    namespace: String,
    /// The workspace whose namespaces' memory passages this cache reads and
    /// writes ([`Self::for_workspace`]).
    workspace: Option<String>,
    #[cfg(unix)]
    _private_files: PrivateFiles,
}

impl Cache {
    /// The cache named by [`ENV`] for passages embedded under `model_key`,
    /// or `None` when the variable is unset or empty.
    pub fn from_env(model_key: &str) -> Result<Option<Self>> {
        match std::env::var_os(ENV) {
            Some(path) if !path.is_empty() => Self::open(Path::new(&path), model_key).map(Some),
            _ => Ok(None),
        }
    }

    pub fn open(path: &Path, model_key: &str) -> Result<Self> {
        if path.is_symlink() {
            return Err(Error::bad("Embedding cache cannot be a symlink"));
        }
        // SQLite's NOFOLLOW rejects links in ancestors too (for example
        // macOS /var -> /private/var). Resolve the parent, never the final
        // component, so ordinary cache paths work without following a file link.
        let name = path
            .file_name()
            .ok_or_else(|| Error::bad("Embedding cache must name a file"))?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonical()?;
        let path = parent.join(name);
        // SQLite inherits the database mode when it creates WAL/SHM files.
        // Restrict the main file before SQLite can write, and repair existing
        // sidecars too: chmod on the database alone leaves their data exposed.
        // (With PostgreSQL the file only names the cache's schema.)
        #[cfg(unix)]
        let private_files = PrivateFiles::acquire(&path)?;
        // A SQLite file opened without following a link, or with
        // GRAPHICLE_DATABASE_URL a schema of the store's database
        // ([`crate::db`]) that the file names.
        let db = crate::db::Database::for_file(&path, true)?.connect()?;
        // Several embedding jobs may share one cache; writes are short.
        db.busy_timeout(Duration::from_secs(60))?;
        if db.engine() == crate::db::Engine::Sqlite {
            db.pragma_update(None, "journal_mode", "WAL")?;
            db.pragma_update(None, "secure_delete", true)?;
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='am_embedding_cache')",
                [],
                |r| r.get(0),
            )?;
            if !exists {
                db.execute_batch(
                    "CREATE TABLE IF NOT EXISTS am_embedding_cache(
                        model_key TEXT NOT NULL,
                        text_sha256 TEXT NOT NULL,
                        vector BLOB NOT NULL,
                        PRIMARY KEY(model_key, text_sha256)
                    ) WITHOUT ROWID",
                )?;
            }
        } else if !db.database().embedding_cache_ready() {
            let exists: bool = db.query_row(
                "SELECT to_regclass(format('%I.am_embedding_cache', current_schema())) IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            if !exists {
                db.execute_batch(
                    "CREATE TABLE IF NOT EXISTS am_embedding_cache(
                        model_key TEXT NOT NULL,
                        text_sha256 TEXT NOT NULL,
                        vector BLOB NOT NULL,
                        PRIMARY KEY(model_key, text_sha256)
                    ) WITHOUT ROWID",
                )?;
            }
            db.database().mark_embedding_cache_ready();
        }
        Ok(Self {
            db,
            namespace: format!("passage:{model_key}"),
            workspace: None,
            #[cfg(unix)]
            _private_files: private_files,
        })
    }

    /// The cached vector for `text`, if any. A malformed entry is a miss.
    pub fn get(&self, text: &str) -> Result<Option<Vec<f64>>> {
        self.get_in(None, text)
    }

    /// The cache for the memory passages of `workspace`'s namespaces; needed
    /// before [`Self::get_in`] or [`Self::put_in`] of a namespace's memory.
    pub fn for_workspace(mut self, workspace: &str) -> Self {
        self.workspace = Some(workspace.to_owned());
        self
    }

    /// The key space of a passage: the shared one for the project's sources
    /// and shared memory (`None`, or a shared scope), and one per workspace
    /// and namespace for a namespace's memory, so a hit never tells one
    /// namespace that another embedded the same words.
    fn space(&self, memory: Option<&MemoryScope>) -> Result<Cow<'_, str>> {
        match memory.and_then(MemoryScope::bind) {
            Some(namespace) => {
                let workspace = self.workspace.as_deref().ok_or_else(|| {
                    Error::bad("A namespace's embedding cache needs its workspace")
                })?;
                Ok(Cow::Owned(format!(
                    "{}{}",
                    self.namespace,
                    namespace_suffix(workspace, namespace)
                )))
            }
            None => Ok(Cow::Borrowed(&self.namespace)),
        }
    }

    /// [`Self::get`] for a memory passage of `memory` (`None`: a source
    /// passage).
    pub fn get_in(&self, memory: Option<&MemoryScope>, text: &str) -> Result<Option<Vec<f64>>> {
        let vector = self
            .db
            .prepare_cached(
                "SELECT vector FROM am_embedding_cache WHERE model_key=? AND text_sha256=?",
            )?
            .query_row(params![self.space(memory)?.as_ref(), sha(text)], |row| {
                Ok(match row.get_ref(0)? {
                    ValueRef::Blob(blob) => decode(blob),
                    _ => None,
                })
            })
            .optional()?;
        Ok(vector.flatten())
    }

    /// Record vectors for texts; an existing entry is kept.
    pub fn put<'a>(&self, entries: impl IntoIterator<Item = (&'a str, &'a [f64])>) -> Result<()> {
        self.put_in(None, entries)
    }

    /// [`Self::put`] for memory passages of `memory` (`None`: source
    /// passages).
    pub fn put_in<'a>(
        &self,
        memory: Option<&MemoryScope>,
        entries: impl IntoIterator<Item = (&'a str, &'a [f64])>,
    ) -> Result<()> {
        let space = self.space(memory)?;
        let tx = self.db.unchecked_transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO am_embedding_cache VALUES(?,?,?) ON CONFLICT DO NOTHING",
            )?;
            for (text, vector) in entries {
                if vector.is_empty() || !vector.iter().all(|x| x.is_finite()) {
                    continue;
                }
                insert.execute(params![space.as_ref(), sha(text), encode(vector)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete, from this cache's file, every entry of `workspace`'s
    /// `namespace` under any model key: the memory passages it embedded.
    /// Returns how many entries were removed.
    pub fn forget_in(&self, workspace: &str, namespace: &str) -> Result<usize> {
        let suffix = namespace_suffix(workspace, namespace);
        let removed = self.db.execute(
            "DELETE FROM am_embedding_cache WHERE substr(model_key,1,8)='passage:' AND length(model_key)>length(CAST(?1 AS TEXT)) AND substr(model_key,length(model_key)-length(CAST(?1 AS TEXT))+1)=CAST(?1 AS TEXT)",
            params![suffix],
        )?;
        self.flush(removed);
        Ok(removed)
    }

    /// Delete the entries of these texts ([`text_key`]) under every model
    /// key and in every key space: the texts were forgotten, whoever embedded
    /// them. Returns how many entries were removed.
    pub fn forget_texts(&self, texts: &BTreeSet<String>) -> Result<usize> {
        if texts.is_empty() {
            return Ok(0);
        }
        // The key spaces, one index seek each: a scan would read every vector.
        let mut spaces = Vec::new();
        let mut after = String::new();
        while let Some(space) = self.db.query_row(
            "SELECT min(model_key) FROM am_embedding_cache WHERE model_key>?",
            [&after],
            |row| row.get::<_, Option<String>>(0),
        )? {
            after.clone_from(&space);
            spaces.push(space);
        }
        let tx = self.db.unchecked_transaction()?;
        let mut removed = 0;
        for space in &spaces {
            for text in texts {
                removed += tx.execute(
                    "DELETE FROM am_embedding_cache WHERE model_key=? AND text_sha256=?",
                    params![space, text],
                )?;
            }
        }
        tx.commit()?;
        self.flush(removed);
        Ok(removed)
    }

    /// After `removed` entries were deleted: flush their pages' prior images
    /// out of the SQLite WAL file.
    fn flush(&self, removed: usize) {
        if removed > 0 && self.db.engine() == crate::db::Engine::Sqlite {
            let _ = self
                .db
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
    }
}

/// The end of every model key of a namespace's memory passages. Neither a
/// workspace id nor a namespace name holds `:`, so the end is unambiguous.
fn namespace_suffix(workspace: &str, namespace: &str) -> String {
    format!(":memory_namespace:{workspace}:{namespace}")
}

/// Delete, from the cache named by [`ENV`], every entry of `workspace`'s
/// `namespace` under any model key: the memory passages it embedded. `None`
/// when no cache is configured.
pub fn forget_namespace(workspace: &str, namespace: &str) -> Result<Option<usize>> {
    let Some(cache) = Cache::from_env("")? else {
        return Ok(None);
    };
    cache.forget_in(workspace, namespace).map(Some)
}

/// Delete, from the cache named by [`ENV`], the entries of these texts
/// ([`Cache::forget_texts`]). `None` when no cache is configured.
pub fn forget_texts(texts: &BTreeSet<String>) -> Result<Option<usize>> {
    let Some(cache) = Cache::from_env("")? else {
        return Ok(None);
    };
    cache.forget_texts(texts).map(Some)
}

/// Whether [`ENV`] names a cache.
pub fn configured() -> bool {
    std::env::var_os(ENV).is_some_and(|path| !path.is_empty())
}

/// The name an embedded text has in the cache.
pub fn text_key(text: &str) -> String {
    sha(text)
}

/// Restricts the files before the first live connection, and holds that
/// permission check valid until the last connection closes. POSIX record
/// locks belong to the process, and closing any
/// descriptor of a file releases all of them, including those SQLite holds for
/// a live connection (sqlite.org/howtocorrupt.html, section 2.2). Without its
/// WAL-index lock, another process takes the connection for gone and resets
/// the shared index under it, which corrupts the file when several jobs share
/// it. Only harden when no cache connection is alive; after all of them close,
/// a cleared or recreated file at the same path needs a new permission check.
#[cfg(unix)]
struct PrivateFiles(std::path::PathBuf);

#[cfg(unix)]
fn private_handles()
-> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, usize>> {
    use std::sync::{Mutex, OnceLock};
    static HANDLES: OnceLock<Mutex<std::collections::HashMap<std::path::PathBuf, usize>>> =
        OnceLock::new();
    HANDLES.get_or_init(Default::default)
}

#[cfg(unix)]
impl PrivateFiles {
    fn acquire(path: &Path) -> std::io::Result<Self> {
        let mut handles = private_handles()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !handles.contains_key(path) {
            private_files(path)?;
        }
        *handles.entry(path.to_path_buf()).or_default() += 1;
        Ok(Self(path.to_path_buf()))
    }
}

#[cfg(unix)]
impl Drop for PrivateFiles {
    fn drop(&mut self) {
        let mut handles = private_handles()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = handles.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                handles.remove(&self.0);
            }
        }
    }
}

#[cfg(unix)]
fn private_files(path: &Path) -> std::io::Result<()> {
    use std::fs::{OpenOptions, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    // With PostgreSQL the file only names the cache's schema, and only the
    // process that creates it writes it ([`crate::db::Database::for_file`],
    // with these permissions): an empty one made here would be refused.
    let named = crate::db::postgres_configured();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(suffix.is_empty() && !named)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(Path::new(&name));
        match file {
            Ok(file) => file.set_permissions(Permissions::from_mode(0o600))?,
            Err(error) if (!suffix.is_empty() || named) && error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn sha(text: &str) -> String {
    graphicle_memory::text::sha256(text.as_bytes())
}

fn encode(vector: &[f64]) -> Vec<u8> {
    vector.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn decode(blob: &[u8]) -> Option<Vec<f64>> {
    if blob.is_empty() || !blob.len().is_multiple_of(8) {
        return None;
    }
    // The length is a multiple of 8, so there is no remainder.
    let vector: Vec<f64> = blob
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| f64::from_le_bytes(*bytes))
        .collect();
    vector.iter().all(|x| x.is_finite()).then_some(vector)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exact_vectors_per_model_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let cache = Cache::open(&path, "model-a").unwrap();
        let vector = vec![0.1, -2.5e-300, 1.0 / 3.0];
        assert_eq!(cache.get("title\ntext").unwrap(), None);
        cache.put([("title\ntext", vector.as_slice())]).unwrap();
        assert_eq!(cache.get("title\ntext").unwrap(), Some(vector.clone()));
        assert_eq!(cache.get("title\nother").unwrap(), None);
        // Another model key never sees the entry; a second handle on the
        // same file does, and an existing entry is not overwritten.
        let other = Cache::open(&path, "model-b").unwrap();
        assert_eq!(other.get("title\ntext").unwrap(), None);
        let again = Cache::open(&path, "model-a").unwrap();
        again.put([("title\ntext", [9.0].as_slice())]).unwrap();
        assert_eq!(again.get("title\ntext").unwrap(), Some(vector));
    }

    #[test]
    fn skips_non_finite_and_rejects_malformed_entries() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(&dir.path().join("cache.sqlite"), "m").unwrap();
        cache
            .put([("nan", [f64::NAN].as_slice()), ("empty", [].as_slice())])
            .unwrap();
        assert_eq!(cache.get("nan").unwrap(), None);
        assert_eq!(cache.get("empty").unwrap(), None);
        assert_eq!(decode(&[0u8; 7]), None);
        assert_eq!(decode(&f64::INFINITY.to_le_bytes()), None);
    }

    /// Whether another process sees a read lock on byte `offset` of `path`.
    /// A child probes it, so this process never opens (and closes) the file.
    /// The child is a fork that never execs: it holds a copy of every
    /// descriptor of this test process until it exits, so it is created and
    /// reaped under [`crate::fork_guard::forking`], while no test that relies
    /// on flock exclusivity runs.
    #[cfg(unix)]
    fn read_locked_elsewhere(path: &Path, offset: i64) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let _forking = crate::fork_guard::forking();
        // SAFETY: the child calls only async-signal-safe functions, then _exit.
        unsafe {
            match libc::fork() {
                -1 => panic!("fork failed"),
                0 => {
                    let fd = libc::open(name.as_ptr(), libc::O_RDWR);
                    let mut lock: libc::flock = std::mem::zeroed();
                    lock.l_type = libc::F_WRLCK as _;
                    lock.l_whence = libc::SEEK_SET as _;
                    lock.l_start = offset as _;
                    lock.l_len = 1;
                    let held = fd >= 0
                        && libc::fcntl(fd, libc::F_GETLK, &mut lock) == 0
                        && lock.l_type == libc::F_RDLCK as libc::c_short;
                    libc::_exit(if held { 0 } else { 1 })
                }
                child => {
                    let mut status = 0;
                    assert_eq!(libc::waitpid(child, &mut status, 0), child);
                    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn another_handle_keeps_the_live_ones_locks() {
        // SQLite's WAL index locks; a PostgreSQL cache has no files to lock.
        if crate::db::postgres_configured() {
            return;
        }
        // Every process with a live WAL connection read-locks byte 128 of the
        // -shm file (SQLite's UNIX_SHM_DMS); a process without it may reset
        // the shared WAL index under that connection.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let shm = dir.path().canonical().unwrap().join("cache.sqlite-shm");
        let first = Cache::open(&path, "m").unwrap();
        first.put([("a", [1.0].as_slice())]).unwrap();
        assert!(read_locked_elsewhere(&shm, 128));
        let second = Cache::open(&path, "m").unwrap();
        assert!(
            read_locked_elsewhere(&shm, 128),
            "opening a second handle released the first one's locks"
        );
        drop(first);
        second.put([("b", [2.0].as_slice())]).unwrap();
        assert!(read_locked_elsewhere(&shm, 128));
        assert_eq!(second.get("a").unwrap(), Some(vec![1.0]));
    }

    /// The files a cache keeps: a SQLite file and its sidecars, or the file
    /// that names a PostgreSQL schema.
    #[cfg(unix)]
    fn suffixes() -> &'static [&'static str] {
        if crate::db::postgres_configured() {
            &[""]
        } else {
            &["", "-wal", "-shm"]
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeps_cache_files_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let cache = Cache::open(&path, "m").unwrap();
        cache.put([("a", [1.0].as_slice())]).unwrap();
        for suffix in suffixes() {
            let file = dir.path().join(format!("cache.sqlite{suffix}"));
            let mode = std::fs::symlink_metadata(&file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{suffix} is {mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rehardens_recreated_cache_after_last_handle_closes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        drop(Cache::open(&path, "m").unwrap());
        // A running service can clear and recreate a cache at the same path.
        std::fs::remove_file(&path).unwrap();
        // On SQLite as an empty, readable file. With PostgreSQL the file
        // names a schema, and an empty one that another process made is
        // refused (`crate::db::Database::schema_in`), so it stays removed.
        if !crate::db::postgres_configured() {
            std::fs::write(&path, []).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let cache = Cache::open(&path, "m").unwrap();
        cache.put([("private passage", [1.0].as_slice())]).unwrap();
        for suffix in suffixes() {
            let file = dir.path().join(format!("cache.sqlite{suffix}"));
            let mode = std::fs::symlink_metadata(file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "recreated {suffix} is {mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_cache() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.sqlite");
        std::fs::write(&target, b"").unwrap();
        let link = dir.path().join("link.sqlite");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(Cache::open(&link, "m").is_err());
    }
}
