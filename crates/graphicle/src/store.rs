//! Native ownership of the same source/revision tables used by the original host.
use crate::db::{
    Connection, OptionalExtension, Params, Transaction, TransactionBehavior, params,
    types::ValueRef,
};
use crate::{Error, Result, digest, id, integer, native, now, string};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    panic::Location,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

/// Minimum interval between best-effort `last_read_at` flushes per
/// `(schema, store, workspace, namespace)`.
const LAST_READ_COALESCE: Duration = Duration::from_secs(60);
type LastReadKey = (String, PathBuf, String, String);
static LAST_READ_FLUSHED: OnceLock<Mutex<HashMap<LastReadKey, Instant>>> = OnceLock::new();

/// A write transaction held longer than this is logged with its call site:
/// every other writer waits for it, up to the 10-second busy timeout.
const SLOW_HOLD: Duration = Duration::from_secs(2);
/// Slow holds kept for `runtime.status`, newest last.
const SLOW_KEPT: usize = 20;

#[derive(Default)]
struct LockStats {
    transactions: u64,
    held: Duration,
    longest: Duration,
    longest_at: String,
    slow: u64,
    recent: VecDeque<(String, f64)>,
    /// Write transactions that waited [`SLOW_HOLD`] or more for the lock.
    slow_waits: u64,
    longest_wait: Duration,
    longest_wait_at: String,
}
static LOCKS: Mutex<LockStats> = Mutex::new(LockStats {
    transactions: 0,
    held: Duration::ZERO,
    longest: Duration::ZERO,
    longest_at: String::new(),
    slow: 0,
    recent: VecDeque::new(),
    slow_waits: 0,
    longest_wait: Duration::ZERO,
    longest_wait_at: String::new(),
});

/// A call site's file relative to its crate (`src/jobs.rs`). Cargo gives
/// rustc absolute paths for path dependencies outside the package being
/// built (this runtime inside an edition's program, for example); lock reports
/// must not reveal the build machine's folders.
fn crate_relative(file: &str) -> &str {
    if let Some(rest) = file.strip_prefix(env!("CARGO_MANIFEST_DIR"))
        && let Some(rest) = rest.strip_prefix(['/', '\\'])
    {
        return rest;
    }
    if Path::new(file).is_absolute()
        && let Some(at) = file.rfind("/src/").or_else(|| file.rfind("\\src\\"))
    {
        return &file[at + 1..];
    }
    file
}

fn record_hold(at: &Location<'_>, held: Duration) {
    let site = format!("{}:{}", crate_relative(at.file()), at.line());
    let mut stats = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    stats.transactions += 1;
    stats.held += held;
    if held > stats.longest {
        stats.longest = held;
        stats.longest_at = site.clone();
    }
    if held >= SLOW_HOLD {
        stats.slow += 1;
        if stats.recent.len() == SLOW_KEPT {
            stats.recent.pop_front();
        }
        stats.recent.push_back((site.clone(), held.as_secs_f64()));
        drop(stats);
        // A diagnostic, not a message for people: logged
        // with the other phase timings (`GRAPHICLE_PHASE_TIMINGS=1`); the
        // counts stay in `lock_report` (`status --json`'s `write_lock`).
        if crate::phase::enabled() {
            eprintln!(
                "graphicle: the write lock was held {:.1} s at {site}; other writers waited",
                held.as_secs_f64()
            );
        }
    }
}

/// A write transaction at `at` waited `waited` for the write lock (another
/// writer, in this process or another, held it).
fn record_wait(at: &Location<'_>, waited: Duration) {
    if waited < SLOW_HOLD {
        return;
    }
    let site = format!("{}:{}", crate_relative(at.file()), at.line());
    let mut stats = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    stats.slow_waits += 1;
    if waited > stats.longest_wait {
        stats.longest_wait = waited;
        stats.longest_wait_at = site.clone();
    }
    drop(stats);
    if crate::phase::enabled() {
        eprintln!(
            "graphicle: waited {:.1} s for the write lock at {site}",
            waited.as_secs_f64()
        );
    }
}

/// Write-lock use by this process: how many write transactions ran, how long
/// they held the lock, the longest hold, recent slow holds by call site, and
/// how often and where a transaction waited long for it.
pub fn lock_report() -> Value {
    let stats = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    json!({"write_transactions":stats.transactions,"held_seconds":stats.held.as_secs_f64(),
        "longest_seconds":stats.longest.as_secs_f64(),"longest_at":stats.longest_at,
        "slow_threshold_seconds":SLOW_HOLD.as_secs_f64(),"slow_holds":stats.slow,
        "slow_waits":stats.slow_waits,"longest_wait_seconds":stats.longest_wait.as_secs_f64(),
        "longest_wait_at":stats.longest_wait_at,
        "recent_slow":stats.recent.iter().map(|(at,s)|json!({"at":at,"seconds":s})).collect::<Vec<_>>()})
}

#[derive(Clone)]
pub struct Store {
    pub directory: Arc<PathBuf>,
    /// The store's file: `reviews.sqlite3`, or for a PostgreSQL store the
    /// data folder's `postgres.json`, which names its schema.
    pub database: Arc<PathBuf>,
    /// This process's connections to the store ([`crate::db`]).
    pub pool: Arc<crate::db::Database>,
    /// Signalled when a job is queued, so an idle worker in this process
    /// starts it at once instead of at its next poll.
    pub wake: Arc<tokio::sync::Notify>,
    /// The size limits of whoever runs this program ([`Store::with_limits`]);
    /// without them, the environment's over Graphicle Core's defaults.
    limits: Option<Arc<crate::limits::Limits>>,
    /// For a store of [`Store::create_postgres`], what keeps another
    /// `import-sqlite` from replacing it while this one copies into it.
    /// Held, never read: released when the last clone is dropped.
    #[allow(dead_code)]
    copying: Option<Arc<crate::db::CopyLock>>,
}
#[path = "memory_scope.rs"]
pub mod scope;

/// Who a request authenticated as. Built only here ([`authenticate_hash`],
/// [`Principal::shared`]): its memory scope is private, so nothing outside
/// this module can give a request another credential's namespace.
#[derive(Clone)]
pub struct Principal {
    pub workspace: String,
    pub credential: String,
    pub hash: String,
    pub role: String,
    scope: scope::MemoryScope,
    self_review: bool,
}
impl Principal {
    /// A principal of shared memory (the owner, a credential without a
    /// namespace, a test or extension that builds one). No public
    /// constructor makes a namespaced principal: only authentication does.
    pub fn shared(workspace: &str, credential: &str, hash: &str, role: &str) -> Self {
        Self {
            workspace: workspace.into(),
            credential: credential.into(),
            hash: hash.into(),
            role: role.into(),
            scope: scope::MemoryScope::shared(),
            self_review: false,
        }
    }
    /// The memory this request reads and writes.
    pub fn memory_scope(&self) -> &scope::MemoryScope {
        &self.scope
    }
    /// The owner set `self_review` on this credential's namespace: its own
    /// credentials (with `propose`) approve its drafts.
    pub fn self_review(&self) -> bool {
        self.self_review && self.scope.is_private()
    }
}

/// The roles a workspace credential may have in Core, besides the owner
/// capability. An installed extension may define more
/// (`Extension::role_permits`).
pub const CREDENTIAL_ROLES: &[&str] = &["reader", "agent", "reviewer", "collector", "runner"];
impl Principal {
    /// Whether the core's role grants `permission`; false for a role the core
    /// does not define.
    pub fn permits(&self, permission: &str) -> bool {
        match self.role.as_str() {
            "owner" => true,
            "reviewer" => ["read", "write", "collect", "propose", "approve"].contains(&permission),
            "collector" => ["read", "collect", "propose"].contains(&permission),
            "runner" => ["read", "propose", "run", "verify"].contains(&permission),
            "agent" => ["read", "propose", "run"].contains(&permission),
            "reader" => permission == "read",
            _ => false,
        }
    }
}
pub fn rows(db: &Connection, sql: &str, arguments: impl Params) -> Result<Vec<Value>> {
    let mut statement = db.prepare(sql)?;
    let names: Vec<String> = statement
        .column_names()
        .iter()
        .map(|x| x.to_string())
        .collect();
    let mapped = statement.query_map(arguments, |row| {
        let mut value = Map::new();
        for (i, name) in names.iter().enumerate() {
            let field = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
                ValueRef::Blob(_) => Value::Null,
            };
            value.insert(name.clone(), field);
        }
        Ok(Value::Object(value))
    })?;
    Ok(mapped.collect::<std::result::Result<Vec<_>, _>>()?)
}
pub fn one(db: &Connection, sql: &str, arguments: impl Params) -> Result<Option<Value>> {
    Ok(rows(db, sql, arguments)?.into_iter().next())
}
pub fn decode(value: &mut Value, key: &str) -> Result<()> {
    if let Some(raw) = value[key].as_str() {
        value[key] = serde_json::from_str(raw)?;
    }
    Ok(())
}
pub fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
pub fn path(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 1000
        || value.starts_with('/')
        || value.contains(['\\', '\0', '\r', '\n'])
        // Windows: a drive (`C:`) or a stream name never names a file
        // under the root.
        || (cfg!(windows) && value.contains(':'))
        || value
            .split('/')
            .any(|v| v.is_empty() || v == "." || v == "..")
    {
        return Err(Error::bad("Use a relative source path without traversal"));
    }
    Ok(value)
}

/// [`path`] for a path an MCP or HTTP client sends. On Windows `\` is
/// accepted as a separator and becomes `/`; traversal, drives and UNC paths
/// (`\\server\share` becomes `//server/share`) are still refused.
pub fn client_path(value: &str) -> Result<std::borrow::Cow<'_, str>> {
    #[cfg(windows)]
    if value.contains('\\') {
        let converted = value.replace('\\', "/");
        path(&converted)?;
        return Ok(std::borrow::Cow::Owned(converted));
    }
    path(value).map(std::borrow::Cow::Borrowed)
}
pub fn hash(value: &str) -> Result<&str> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        Err(Error::bad("Expected lowercase SHA-256"))
    } else {
        Ok(value)
    }
}

/// One manifest entry of a committing sync: whether its content still needs
/// analysis or chunk rows.
struct SyncDocument {
    path: String,
    sha: String,
    bytes: usize,
    analyze: bool,
    chunk: bool,
}

/// Documents a commit loads, analyses and chunks at a time (at most
/// [`crate::limits::REQUEST_BYTES`] of text).
const COMMIT_BATCH_FILES: usize = 512;
/// Maximum raw text bytes buffered in a single multi-row `INSERT` statement
/// for `repo_objects`, `repo_parses`, or `repo_chunks`.
const SYNC_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Maximum distinct SHA-256 digests requested per batched `repo_objects` read.
const BLOB_BATCH_SHAS: usize = 256;

/// Load many `repo_objects` blobs for one repository in batched queries
/// (`json_each` on SQLite, `ANY(text[])` on PostgreSQL) instead of one
/// round trip per SHA-256.
pub(crate) fn blobs_batch(
    db: &Connection,
    repository: &str,
    shas: &[&str],
) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    if shas.is_empty() {
        return Ok(out);
    }
    let unique: BTreeSet<&str> = shas.iter().copied().collect();
    let unique: Vec<&str> = unique.into_iter().collect();
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let query = if sqlite {
        "SELECT sha256,content FROM repo_objects WHERE repository_id=? AND sha256 IN (SELECT value FROM json_each(?))"
    } else {
        "SELECT sha256,content FROM repo_objects WHERE repository_id=? AND sha256 = ANY(CAST(?::text AS text[]))"
    };
    let mut stmt = db.prepare_cached(query)?;
    for chunk in unique.chunks(BLOB_BATCH_SHAS) {
        let arg = if sqlite {
            json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        let mut rows = stmt.query(params![repository, arg])?;
        while let Some(row) = rows.next()? {
            let sha: String = row.get(0)?;
            let content: String = row.get(1)?;
            out.insert(sha, content);
        }
    }
    Ok(out)
}

/// The search chunks of `content` at `path`: forty lines each, indexed with
/// the path's words, the text and the text's words.
fn chunk_rows(path: &str, content: &str) -> Vec<(usize, usize, String)> {
    let path_words = graphicle_memory::text::words(path).join(" ");
    content
        .split_inclusive('\n')
        .collect::<Vec<_>>()
        .chunks(40)
        .enumerate()
        .map(|(number, chunk)| {
            let line = number * 40 + 1;
            let text = chunk.join("");
            let indexed = format!(
                "{path_words}\n{text}\n{}",
                graphicle_memory::text::words(&text).join(" ")
            );
            (line, line + chunk.len() - 1, indexed)
        })
        .collect()
}

/// The `repo_parses` row of `content` at `path`: its revision and analysis,
/// within the native `analyze` request's `limits`. Limits never fail an
/// analysis. An analysis that fails otherwise is recorded as skipped, with
/// the reason, and the file stays searchable as text. Limited and skipped
/// analyses carry `revisions[1]` (the limited revision), so a change of the
/// limits redoes them; complete ones carry `revisions[0]`.
///
/// A failure that is not about the file is not cached as the file's: a
/// parser that is missing or incompatible fails the commit, and a parse that
/// did not finish (a timeout under load) or a caught panic is recorded under
/// a revision the next sync treats as outdated, so each sync retries it once.
fn analysis_row(
    path: &str,
    content: &str,
    limits: &Value,
    revisions: [&str; 2],
) -> Result<(String, String)> {
    let analysis = match native(
        "analyze",
        json!({"path":path,"content":content,"limits":limits}),
    ) {
        Ok(analysis) => analysis,
        Err(error) if parser_unavailable(&error.message) => {
            return Err(Error::bad(format!(
                "Could not analyse {path}: {}. Reinstall Graphicle",
                error.message
            )));
        }
        Err(error) => {
            let revision = if transient_failure(&error.message) {
                format!("{}+retry", revisions[1])
            } else {
                revisions[1].to_string()
            };
            let skipped = graphicle_memory::structure::skipped(&error.message);
            return Ok((revision, skipped.to_string()));
        }
    };
    let revision = if analysis.get("limited").is_some() || analysis.get("skipped").is_some() {
        revisions[1]
    } else {
        revisions[0]
    };
    Ok((revision.to_string(), analysis.to_string()))
}

/// An analysis error that is about this installation, not the file.
fn parser_unavailable(message: &str) -> bool {
    message.starts_with("Bundled parser unavailable")
        || message.starts_with("Parser grammar is incompatible")
}

/// An analysis error that may not recur: a parse that did not finish (a
/// timeout under load) or a caught panic.
fn transient_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.starts_with("Source parsing did not complete")
        || message.starts_with("Native operation failed")
        || lower.contains("timeout")
        || lower.contains("timed out")
}

/// The files of `repository`'s current heads whose structure analysis was
/// limited (`[{path, limit, reason}]`) or skipped (`[{path, reason}]`), in
/// path order. Complete analyses carry `structure::REVISION`, so only the
/// others are read.
pub fn analysis_report(db: &Connection, repository: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut statement = db.prepare_cached(
        "SELECT h.path,p.data FROM repo_heads h JOIN repo_parses p ON p.repository_id=h.repository_id AND p.path=h.path AND p.sha256=h.sha256 WHERE h.repository_id=? AND p.revision!=? ORDER BY h.path",
    )?;
    let rows = statement.query_map(
        params![repository, graphicle_memory::structure::REVISION],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?;
    let (mut limited, mut skipped) = (Vec::new(), Vec::new());
    for row in rows {
        let (path, data) = row?;
        let analysis: Value = serde_json::from_str(&data)?;
        if analysis.get("skipped").is_some() {
            skipped.push(json!({"path":path,"reason":analysis["issues"][0]}));
        } else if let Some(limit) = analysis["limited"].as_str() {
            let reason = graphicle_memory::structure::limit_issues(&analysis).join("; ");
            limited.push(json!({"path":path,"limit":limit,"reason":reason}));
        }
    }
    Ok((limited, skipped))
}

impl Store {
    /// The store of the data folder `directory`: its SQLite file, or its
    /// schema of the configured PostgreSQL database ([`crate::db`]),
    /// created on first use and brought up to this program's tables.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(directory.as_ref(), None)
    }

    /// A new PostgreSQL store for `directory`, beside the SQLite store it
    /// may hold, to copy a store into (`graphicle import-sqlite`,
    /// `graphicle restore`). It is marked unfinished, and every opener
    /// refuses it, until [`Store::finish`]: a copy that is stopped before
    /// it commits never leaves a store that opens empty. Its file names
    /// `origin`, the command copying, for the refusal's instruction.
    pub fn create_postgres(directory: &Path, origin: crate::db::Origin) -> Result<Self> {
        if !crate::db::postgres_configured() {
            return Err(Error::bad(format!("Set {} first", crate::db::URL_ENV)));
        }
        if directory.join(crate::db::SCHEMA_FILE).is_file() {
            return Err(Error::bad(
                "This data folder already has a PostgreSQL store",
            ));
        }
        Self::open_with(directory, Some(origin))
    }

    /// Mark a store of [`Store::create_postgres`] finished, once what was
    /// copied into it has committed: from then on it opens.
    pub fn finish(&self) -> Result<()> {
        Ok(self.pool.finish()?)
    }

    /// `copy`: a new unfinished store for this command to copy into
    /// ([`Store::create_postgres`]).
    fn open_with(directory: &Path, copy: Option<crate::db::Origin>) -> Result<Self> {
        if crate::db::read_only() {
            if copy.is_some() {
                return Err(Error::bad(crate::db::READ_ONLY_REFUSAL));
            }
            return Self::open_read_only(directory);
        }
        let beside_sqlite = copy.is_some();
        if directory.is_symlink() {
            return Err(Error::bad("Data directory cannot be a symlink"));
        }
        std::fs::create_dir_all(directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        if crate::db::postgres_configured()
            && !beside_sqlite
            && !directory.join(crate::db::SCHEMA_FILE).is_file()
            && directory.join(crate::db::SQLITE_FILE).is_file()
        {
            // GRAPHICLE_DATABASE_URL asks for PostgreSQL, and this folder's
            // store is SQLite: never start an empty store beside it (it
            // would look like the data were lost), and never use the SQLite
            // store while the setting says otherwise.
            return Err(Error::bad(format!(
                "{} holds a SQLite store; copy it into PostgreSQL first with graphicle --data-dir {} import-sqlite, or unset {} to keep using it",
                directory.display(),
                directory.display(),
                crate::db::URL_ENV
            )));
        }
        let (pool, copying) = match copy {
            Some(origin) => {
                let (pool, lock) = crate::db::Database::create_unfinished(
                    &crate::db::schema_file(directory),
                    origin,
                )?;
                (pool, Some(Arc::new(lock)))
            }
            None => (crate::db::Database::for_directory(directory, true)?, None),
        };
        let store = Self {
            directory: Arc::new(directory.to_path_buf()),
            database: Arc::new(crate::db::store_file(directory)),
            pool,
            wake: Arc::new(tokio::sync::Notify::new()),
            limits: None,
            copying,
        };
        if let Err(error) = store.migrate() {
            if beside_sqlite {
                // Its schema too: nothing else names it, or would drop it.
                let _ = store.pool.discard();
            }
            return Err(error);
        }
        #[cfg(unix)]
        if store.pool.engine() == crate::db::Engine::Sqlite {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                store.database.as_ref(),
                std::fs::Permissions::from_mode(0o600),
            )?;
        }
        // Files earlier releases kept of documents that were forgotten: before
        // the next step, whose backup would hold them. The store opens without
        // this too: it is tried again next time.
        if !beside_sqlite && let Err(error) = crate::deletion::remove_left_originals(&store) {
            eprintln!(
                "graphicle: stored files of forgotten documents were not removed: {}",
                error.message
            );
        }
        // Turns earlier releases stored of prompts that were private in full.
        // Tried again next time as well.
        if !beside_sqlite && let Err(error) = crate::private_turns::forget_stored(&store) {
            eprintln!(
                "graphicle: stored turns whose prompt was private were not removed: {}",
                error.message
            );
        }
        Ok(store)
    }

    /// [`Store::open`] in read-only mode ([`crate::db::read_only`]): the
    /// SQLite or PostgreSQL store of `directory` as it is, never created,
    /// migrated or changed. Its version stamp must be this program's version,
    /// so that its tables are the ones this program reads; open it once
    /// without read-only mode to bring it up to date. On PostgreSQL, sessions
    /// run with `default_transaction_read_only = on` and require only `USAGE`
    /// on the schema plus `SELECT` on its tables.
    fn open_read_only(directory: &Path) -> Result<Self> {
        if directory.is_symlink() {
            return Err(Error::bad("Data directory cannot be a symlink"));
        }
        // A folder with no store is named as such before its version is
        // read: it has none, and opening it without --read-only would create
        // an empty store there.
        if !crate::db::Database::exists(directory) {
            return Err(Error::bad(format!(
                "There is no Graphicle data folder at {}",
                directory.display()
            )));
        }
        let engine = crate::db::Database::engine_of(directory);
        if engine == crate::db::Engine::Sqlite && crate::db::postgres_configured() {
            return Err(Error::bad(format!(
                "{} holds a SQLite store; copy it into PostgreSQL first with graphicle --data-dir {} import-sqlite, or unset {} to keep using it",
                directory.display(),
                directory.display(),
                crate::db::URL_ENV
            )));
        }
        let ours = env!("CARGO_PKG_VERSION");
        match crate::terminal::data_version(directory) {
            Some(recorded) if recorded == ours => {}
            recorded => {
                return Err(Error::bad(format!(
                    "Read-only mode opens a data folder last used by this version of Graphicle ({ours}); {} was last used by {}. Open it once without --read-only to update it.",
                    directory.display(),
                    recorded.as_deref().unwrap_or("an unknown version")
                )));
            }
        }
        // On SQLite, an immutable read sees the database file only: commits
        // still in its write-ahead log (a store another process has open, or
        // one copied while open) would be missing.
        if engine == crate::db::Engine::Sqlite {
            let log = directory.join(format!("{}-wal", crate::db::SQLITE_FILE));
            if std::fs::metadata(&log).is_ok_and(|m| m.len() > 0) {
                return Err(Error::bad(format!(
                    "Read-only mode reads a store whose write-ahead log is empty; {} holds commits. Close every program using the store, or open it once without --read-only, then try again.",
                    log.display()
                )));
            }
        }
        let store = Self::existing(directory)?.ok_or_else(|| {
            Error::bad(format!(
                "There is no Graphicle data folder at {}",
                directory.display()
            ))
        })?;
        let db = store.pool.connect()?;
        check_reader(&db)?;
        if !namespace_schema_ready(&db)? {
            return Err(Error::bad(format!(
                "Read-only mode needs a store upgraded to store format {READER_FORMAT}; {} does not have the memory-namespace tables and columns yet. Open it once without --read-only to update it.",
                directory.display()
            )));
        }
        Ok(store)
    }

    /// The store of `directory` when it has one, without creating or
    /// migrating anything (read-only commands, offboarding).
    pub fn existing(directory: impl AsRef<Path>) -> Result<Option<Self>> {
        let directory = directory.as_ref();
        if !crate::db::Database::exists(directory) {
            return Ok(None);
        }
        let pool = crate::db::Database::for_directory(directory, false)?;
        Ok(Some(Self {
            directory: Arc::new(directory.to_path_buf()),
            database: Arc::new(crate::db::store_file(directory)),
            pool,
            wake: Arc::new(tokio::sync::Notify::new()),
            limits: None,
            copying: None,
        }))
    }

    /// Bring the schema up to this program's tables. A store already at
    /// this program's schema digest changes nothing and takes no lock; else
    /// every migration runs in one transaction that holds the write lock,
    /// so two processes opening a store at once never race, and a migration
    /// that fails changes nothing.
    fn migrate(&self) -> Result<()> {
        migrate_pool(&self.pool)
    }
    /// This store's schema name (`main` for SQLite).
    pub fn schema(&self) -> &str {
        &self.pool.schema
    }
    /// Which database this store is in.
    pub fn engine(&self) -> crate::db::Engine {
        self.pool.engine()
    }
}

/// The migrations every store runs, on either engine, after its readers
/// table: each `CREATE … IF NOT EXISTS`, column added later and data
/// migration.
fn run_migrations(db: &Connection) -> Result<()> {
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    // Record store format 2 before any table receives a `memory_namespace`
    // column (including `schema.sql` on a fresh store), so earlier releases
    // refuse the store even if a non-transactional SQLite migration stops
    // partway through.
    require_namespace_reader(db)?;
    db.execute_batch(include_str!("schema.sql"))?;
    if sqlite {
        // SQLite stores have kept an FTS5 index of passage text since the
        // first release. Nothing queries it; PostgreSQL stores have none.
        db.execute_batch(SQLITE_SEARCH)?;
    }
    db.execute_batch(include_str!("workflow_schema.sql"))?;
    db.execute_batch(include_str!("expansion_schema.sql"))?;
    db.execute_batch(include_str!("projection_schema.sql"))?;
    ensure_column(db, "gf_episodes", "parent_episode", "TEXT")?;
    db.execute_batch(include_str!("temporal_schema.sql"))?;
    crate::temporal_graph::migrate(db)?;
    crate::graph_delta::migrate(db)?;
    db.execute_batch(include_str!("product_schema.sql"))?;
    crate::work_state::migrate(db)?;
    // Memory namespaces: a nullable `memory_namespace` on credentials and on
    // every table of agent-written memory and its caches (NULL: shared, as
    // before). Store format 2 was recorded above ([`require_namespace_reader`]).
    ensure_column(db, "credentials", "memory_namespace", "TEXT")?;
    for &(table, parent) in crate::memory_scope::TABLES {
        if table_exists(db, table)? {
            ensure_column(db, table, "memory_namespace", "TEXT")?;
            // Constant names, never a client's. SQLite serves
            // `IS NOT DISTINCT FROM` (its `IS`) from an index; PostgreSQL
            // cannot, so there the index would only cost every insert, and
            // the queries filter by the parent's own index
            // ([`POSTGRES_PARENTS`] where the table's schema has none).
            db.execute_batch(&if sqlite {
                format!(
                    "CREATE INDEX IF NOT EXISTS {table}_namespace_lookup ON {table}({parent},memory_namespace)"
                )
            } else {
                format!("DROP INDEX IF EXISTS {table}_namespace_lookup")
            })?;
        }
    }
    if !sqlite {
        db.execute_batch(POSTGRES_PARENTS)?;
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS am_work_state_shared ON am_work_state(repository_id,id) WHERE memory_namespace IS NULL;
             CREATE INDEX IF NOT EXISTS am_work_state_ns ON am_work_state(repository_id,memory_namespace,id) WHERE memory_namespace IS NOT NULL;
             CREATE INDEX IF NOT EXISTS gf_stale_id_pattern ON gf_stale(workspace,kind,id text_pattern_ops);
             CREATE INDEX IF NOT EXISTS gf_stale_id_c ON gf_stale(workspace,id COLLATE \"C\");
             CREATE INDEX IF NOT EXISTS gf_stale_kind_id_c ON gf_stale(workspace,kind,id COLLATE \"C\");
             CREATE INDEX IF NOT EXISTS gf_dependencies_dep_pattern ON gf_dependencies(workspace,dependent_kind,dependent_id text_pattern_ops);
             CREATE INDEX IF NOT EXISTS gf_dependencies_dep_c ON gf_dependencies(workspace,dependent_kind,dependent_id COLLATE \"C\");",
        )?;
    }
    crate::memory_scope::migrate(db)?;
    // Each folder's freshness record.
    crate::fresh::migrate(db)?;
    // Documents' mention links to code symbols.
    crate::doc_links::migrate(db)?;
    // Each project's passage index, which `context` reads.
    crate::passage_index::migrate(db)?;
    ensure_column(
        db,
        "gf_cross_unresolved",
        "exporter_episodes",
        "TEXT NOT NULL DEFAULT '{}'",
    )?;
    ensure_column(db, "gf_cross_link_state", "surface", "TEXT")?;
    ensure_column(db, "gf_cross_link_state", "mentions", "TEXT")?;
    // Coverage rows carry the granularity of the upload that produced
    // them (`test` or `file`); rows written before the column existed
    // were all per-test.
    ensure_column(
        db,
        "gf_test_coverage",
        "granularity",
        "TEXT NOT NULL DEFAULT 'test'",
    )?;
    // Projects earlier `graphicle pr` runs registered are PR scratch
    // copies: they no longer make imports ambiguous.
    crate::graph_projection::mark_legacy_pr_projects(db)?;
    // Extension tables last: they may reference core tables. Stores
    // keep every table, so an edition without an extension ignores its
    // tables.
    crate::extension::installed().migrate(db)?;
    // Captured session turns stored by an earlier build get the current
    // credential redaction, once.
    crate::capture::redact_stored(db)?;
    Ok(())
}

/// The parent's index of the namespaced tables that have no other: removing
/// a project or a job looks its rows up by it. On SQLite their
/// `_namespace_lookup` index starts with the same column.
const POSTGRES_PARENTS: &str = "
    CREATE INDEX IF NOT EXISTS repo_events_project ON repo_events(repository_id);
    CREATE INDEX IF NOT EXISTS am_model_calls_project ON am_model_calls(repository_id);
    CREATE INDEX IF NOT EXISTS am_call_reservations_job ON am_call_reservations(job_id);
    CREATE INDEX IF NOT EXISTS am_claim_events_project ON am_claim_events(repository_id);
    CREATE INDEX IF NOT EXISTS am_entities_project ON am_entities(repository_id);";

/// The FTS5 index of `repo_chunks` that SQLite stores keep.
const SQLITE_SEARCH: &str = "
                CREATE VIRTUAL TABLE IF NOT EXISTS repo_search USING fts5(index_text,
                    content='repo_chunks', content_rowid='id', tokenize='porter unicode61');
                CREATE TRIGGER IF NOT EXISTS repo_chunks_insert AFTER INSERT ON repo_chunks BEGIN
                    INSERT INTO repo_search(rowid,index_text) VALUES(new.id,new.index_text);
                END;
                CREATE TRIGGER IF NOT EXISTS repo_chunks_delete AFTER DELETE ON repo_chunks BEGIN
                    INSERT INTO repo_search(repo_search,rowid,index_text) VALUES('delete',old.id,old.index_text);
                END;";

/// Remove the words of deleted source texts from SQLite's full-text index:
/// it only marks a removed row, whose words stay in the file until the index
/// is merged. Run where a deletion promises that the text is gone. Setting
/// the index's own `secure-delete` instead would slow every sync down.
pub(crate) fn merge_search(db: &Connection) -> Result<()> {
    if db.engine() == crate::db::Engine::Sqlite && table_exists(db, "repo_search")? {
        db.execute(
            "INSERT INTO repo_search(repo_search) VALUES('optimize')",
            [],
        )?;
    }
    Ok(())
}

/// Bring the schema of `pool` up to this program's tables ([`Store::open`];
/// also the scratch schemas of [`crate::archive`]).
pub fn migrate_pool(pool: &Arc<crate::db::Database>) -> Result<()> {
    if pool.engine() == crate::db::Engine::Sqlite {
        // As every SQLite release opened its store: refuse a store for a
        // newer program, then every migration, each idempotent.
        let db = pool.connect()?;
        check_reader(&db)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(READERS)?;
        return run_migrations(&db);
    }
    {
        let digest = schema_digest();
        let mut db = pool.connect()?;
        // A store that needs a newer program is refused before anything in
        // it changes.
        check_reader(&db)?;
        if schema_current(&db, &digest)? {
            return Ok(());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_reader(&tx)?;
        if !schema_current(&tx, &digest)? {
            let db: &Connection = &tx;
            db.execute_batch("SET LOCAL client_min_messages = warning")?;
            db.execute_batch(include_str!("functions.sql"))?;
            db.execute_batch(READERS)?;
            db.execute_batch(STORE_SCHEMA)?;
            ensure_column(db, "store_schema", "tables", "BIGINT NOT NULL DEFAULT 0")?;
            run_migrations(db)?;
            // Every table gets its `rowid` last, so that it follows the
            // columns positional inserts name.
            db.execute_batch("SELECT graphicle_add_rowids()")?;
            let count = tables(db)?.len() as i64;
            db.execute(
                "INSERT INTO store_schema(id,digest,version,tables,updated_at) VALUES(1,?,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET digest=excluded.digest,version=excluded.version,tables=excluded.tables,updated_at=excluded.updated_at",
                params![digest, env!("CARGO_PKG_VERSION"), count, now()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

impl Store {
    /// This store with the size limits of the running program's
    /// configuration file and environment ([`crate::limits`]).
    pub fn with_limits(mut self, limits: crate::limits::Limits) -> Self {
        self.limits = Some(Arc::new(limits));
        self
    }
    /// The size limits in effect: those set with [`Store::with_limits`],
    /// else the environment's over Graphicle Core's defaults.
    pub fn limits(&self) -> Result<crate::limits::Limits> {
        match &self.limits {
            Some(limits) => Ok(**limits),
            None => crate::limits::Limits::from_environment(&BTreeMap::new()),
        }
    }
    /// A connection from this process's pool for the store.
    pub fn connect(&self) -> Result<Connection> {
        Ok(self.pool.connect()?)
    }
    /// A write transaction: it takes the store's write lock up front (as
    /// SQLite's `BEGIN IMMEDIATE` did), so a read-then-write never races
    /// another writer. Keep the work inside short; long holds are logged
    /// with the caller's location.
    #[track_caller]
    pub fn transaction<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let at = Location::caller();
        let mut db = self.connect()?;
        let asked = Instant::now();
        let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate);
        record_wait(at, asked.elapsed());
        let transaction = transaction?;
        let started = Instant::now();
        let outcome = (|| {
            let value = f(&transaction)?;
            transaction.commit()?;
            Ok(value)
        })();
        record_hold(at, started.elapsed());
        if outcome.is_ok() {
            // SQLite: keep the write-ahead log bounded under constant reads.
            let _ = db.bound_wal();
        }
        outcome
    }
    /// A write transaction that does not take the store's write lock: for
    /// counters (one row, updated in place), whose row lock is enough to
    /// order concurrent updates. Its writes never wait behind a long writer
    /// such as an indexing job.
    pub fn counter<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.connect()?;
        let transaction = db.row_lock_transaction()?;
        let value = f(&transaction)?;
        transaction.commit()?;
        let _ = db.bound_wal();
        Ok(value)
    }
    /// A read-only snapshot (`REPEATABLE READ READ ONLY` on PostgreSQL;
    /// `BEGIN DEFERRED` with `query_only` in SQLite's WAL mode): it never
    /// takes or waits for the write lock, so long reads run beside writers
    /// and each other. A write inside it fails at once.
    pub fn read<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.connect()?;
        let transaction = db.read_transaction()?;
        let value = f(&transaction)?;
        transaction.commit()?;
        Ok(value)
    }
    fn should_flush_last_read(&self, workspace: &str, namespace: &str) -> bool {
        let key = (
            self.pool.schema.clone(),
            self.database.to_path_buf(),
            workspace.to_owned(),
            namespace.to_owned(),
        );
        let now = Instant::now();
        let mut map = LAST_READ_FLUSHED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = map.get(&key)
            && now.duration_since(*last) < LAST_READ_COALESCE
        {
            return false;
        }
        if map.len() >= 4096 {
            map.retain(|_, at| now.duration_since(*at) < LAST_READ_COALESCE);
            if map.len() >= 4096 {
                map.clear();
            }
        }
        map.insert(key, now);
        true
    }
    fn clear_last_read_coalesce(&self, workspace: &str, namespace: &str) {
        if let Some(map) = LAST_READ_FLUSHED.get() {
            let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
            map.remove(&(
                self.pool.schema.clone(),
                self.database.to_path_buf(),
                workspace.to_owned(),
                namespace.to_owned(),
            ));
        }
    }
    fn touch_namespace_timestamp(&self, workspace: &str, namespace: &str, permission: &str) {
        if crate::db::read_only() {
            return;
        }
        if permission == "read" {
            if !self.should_flush_last_read(workspace, namespace) {
                return;
            }
            let _ = self.counter(|db| {
                db.execute(
                    "UPDATE am_memory_namespaces SET last_read_at=? WHERE workspace_id=? AND name=?",
                    params![now(), workspace, namespace],
                )?;
                Ok(())
            });
        } else {
            let _ = self.counter(|db| {
                db.execute(
                    "UPDATE am_memory_namespaces SET last_write_at=? WHERE workspace_id=? AND name=?",
                    params![now(), workspace, namespace],
                )?;
                Ok(())
            });
        }
    }
    #[track_caller]
    pub fn authorized<T>(
        &self,
        workspace: &str,
        token: &str,
        permission: &str,
        f: impl FnOnce(&Transaction<'_>, &Principal) -> Result<T>,
    ) -> Result<T> {
        if token.len() > 512 {
            return Err(Error::denied());
        }
        let mut namespace: Option<String> = None;
        let result = self.transaction(|db| {
            let hash = graphicle_memory::text::sha256(token.as_bytes());
            let mut principal = authorize_hash(db, workspace, &hash, permission)?;
            // On PostgreSQL, `self.transaction` holds the schema advisory lock
            // for read-then-write safety, and a namespaced call also takes
            // `FOR KEY SHARE` on its namespace row so any `FOR UPDATE`
            // (`namespace_delete` / `import`) waits for every in-flight
            // namespaced writer (including row-locked writers via
            // [`Store::authorized_row_locked`]) and blocks new ones until it
            // commits. Re-authorizing after the lock catches credentials that
            // `erase` revoked while this transaction waited. SQLite already
            // serializes writers through `BEGIN IMMEDIATE`.
            if let Some(bound) = principal.memory_scope().bind() {
                let bound = bound.to_owned();
                if db.engine() == crate::db::Engine::Postgres {
                    lock_namespace_for_write(db, workspace, &bound)?;
                    principal = authorize_hash(db, workspace, &hash, permission)?;
                }
                namespace = Some(bound);
            }
            f(db, &principal)
        })?;
        if let Some(namespace) = namespace {
            self.touch_namespace_timestamp(workspace, &namespace, permission);
        }
        Ok(result)
    }
    /// Private-namespace write transaction that enforces an intra-namespace cap
    /// or read-then-write invariant (such as `work_state.write`): on
    /// PostgreSQL, acquires `FOR NO KEY UPDATE` on `am_memory_namespaces` to
    /// serialize writers within the same namespace against each other and
    /// against `FOR UPDATE` (`erase` / `revoke`), without blocking unrelated
    /// namespaces or shared-scope transactions; shared-scope callers acquire
    /// the schema advisory lock; SQLite uses `BEGIN IMMEDIATE`.
    #[track_caller]
    pub(crate) fn authorized_row_locked_serialized<T>(
        &self,
        workspace: &str,
        token: &str,
        permission: &str,
        f: impl FnOnce(&Transaction<'_>, &Principal) -> Result<T>,
    ) -> Result<T> {
        if token.len() > 512 {
            return Err(Error::denied());
        }
        if self.engine() == crate::db::Engine::Sqlite {
            return self.authorized(workspace, token, permission, f);
        }
        let mut namespace: Option<String> = None;
        let result = {
            let mut db = self.connect()?;
            let tx = db.row_lock_transaction()?;
            let hash = graphicle_memory::text::sha256(token.as_bytes());
            let mut principal = authorize_hash(&tx, workspace, &hash, permission)?;
            if let Some(bound) = principal.memory_scope().bind() {
                let bound = bound.to_owned();
                lock_namespace_for_serialized_write(&tx, workspace, &bound)?;
                principal = authorize_hash(&tx, workspace, &hash, permission)?;
                namespace = Some(bound);
            } else {
                // Shared-scope callers keep the schema-wide write lock.
                tx.advisory_xact_lock()?;
                principal = authorize_hash(&tx, workspace, &hash, permission)?;
            }
            let value = f(&tx, &principal)?;
            tx.commit()?;
            value
        };
        if let Some(namespace) = namespace {
            self.touch_namespace_timestamp(workspace, &namespace, permission);
        }
        Ok(result)
    }
    /// `authorized` for operations that only read: a read-only snapshot.
    pub fn authorized_read<T>(
        &self,
        workspace: &str,
        token: &str,
        permission: &str,
        f: impl FnOnce(&Transaction<'_>, &Principal) -> Result<T>,
    ) -> Result<T> {
        if token.len() > 512 {
            return Err(Error::denied());
        }
        let mut namespace: Option<String> = None;
        let result = self.read(|db| {
            let principal = authorize_hash(
                db,
                workspace,
                &graphicle_memory::text::sha256(token.as_bytes()),
                permission,
            )?;
            let value = f(db, &principal)?;
            namespace = principal.memory_scope().bind().map(str::to_owned);
            Ok(value)
        })?;
        if let Some(namespace) = namespace {
            self.touch_namespace_timestamp(workspace, &namespace, "read");
        }
        Ok(result)
    }
    /// Replace the workspace's owner key. `keep` is given the new key before
    /// the change is made, so that it is never lost; when it fails, nothing
    /// changes. The old key then opens nothing: jobs it queued are cancelled,
    /// sign-ins it began end, and answers cached for it are not used again.
    /// What the service does by itself goes on. Only for a program that opens
    /// the store: over HTTP, whoever had taken a key could lock its owner out.
    pub fn renew_owner_key(
        &self,
        workspace: &str,
        token: &str,
        keep: impl Fn(&str) -> Result<()>,
    ) -> Result<Value> {
        self.authorized(workspace, token, "admin", |db, p| {
            if p.credential != "owner" {
                return Err(Error::bad(
                    "This is a member's key; only the workspace's owner key can be replaced. Revoke a member's key and give a new one instead",
                ));
            }
            let fresh = format!("{}{}", id(), id());
            let hash = graphicle_memory::text::sha256(fresh.as_bytes());
            let stamp = now();
            db.execute(
                "UPDATE workspaces SET capability_hash=? WHERE id=?",
                params![hash, workspace],
            )?;
            let cancelled = db.execute(
                "UPDATE am_jobs SET state='cancelled',updated_at=? WHERE principal_hash=? AND kind NOT IN ('project','link') AND state IN ('queued','retry','running')",
                params![stamp, p.hash],
            )?;
            db.execute(
                "UPDATE am_jobs SET state='queued',lease_token=NULL,lease_until=NULL,updated_at=? WHERE principal_hash=? AND state='running'",
                params![stamp, p.hash],
            )?;
            for table in ["am_jobs", "am_observer_notes", "am_observer_reflections"] {
                db.execute(
                    &format!("UPDATE {table} SET principal_hash=? WHERE principal_hash=?"),
                    params![hash, p.hash],
                )?;
            }
            // Sign-ins to a connector that were begun with the old key; each
            // goes with the secret it keeps (`ON DELETE CASCADE`).
            db.execute(
                "DELETE FROM am_secrets WHERE id IN (SELECT verifier_secret FROM am_oauth_pending WHERE principal_hash=?)",
                [&p.hash],
            )?;
            crate::invalidation::permissions_changed(
                db,
                workspace,
                Some(&p.hash),
                &[],
                "owner_key_renewed",
            )?;
            crate::extension::installed().credential_revoked(db, workspace, "owner")?;
            // Whoever had the old key could have made some of these.
            let others = rows(
                db,
                "SELECT id,label,role,memory_namespace,created_at,expires_at FROM credentials WHERE workspace_id=? AND revoked_at IS NULL ORDER BY created_at DESC,id",
                [workspace],
            )?;
            keep(&fresh)?;
            Ok(json!({"renewed":true,"workspace":workspace,"cancelled_jobs":cancelled,"other_keys":others}))
        })
    }
    pub fn create_workspace(&self, name: &str) -> Result<Value> {
        string(&json!({"name":name}), "name", 100)?;
        self.transaction(|db| {
            let count:i64=db.query_row("SELECT count(*) FROM workspaces",[],|r|r.get(0))?;
            if count>=100{return Err(Error::bad("Workspace limit reached"));}
            let identifier=id();let token=format!("{}{}",id(),id());let stamp=now();
            db.execute("INSERT INTO workspaces VALUES(?,?,?,?,0)",params![identifier,graphicle_memory::text::sha256(token.as_bytes()),name.trim(),stamp])?;
            Ok(json!({"id":identifier,"name":name.trim(),"capability":token,"version":0,"created_at":stamp}))
        })
    }
    pub fn workspace(&self, workspace: &str, token: &str) -> Result<Value> {
        self.authorized_read(workspace, token, "read", |db, p| {
            let mut row = one(
                db,
                "SELECT id,name,created_at,version FROM workspaces WHERE id=?",
                [workspace],
            )?
            .ok_or_else(Error::denied)?;
            row["credential_role"] = json!(p.role);
            Ok(row)
        })
    }
    pub fn grant(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"admin",|db,p| {
            let role=string(args,"role",30)?;
            if !CREDENTIAL_ROLES.contains(&role) {
                // A role an installed extension defines, which it may refuse
                // a new credential on.
                let extensions=crate::extension::installed();
                if extensions.role_permits(db,workspace,role,"read")?.is_none() {return Err(Error::bad("Invalid credential role"));}
                extensions.grant_role(db,workspace,role)?;
            }
            let label=string(args,"label",100)?; let token=format!("{}{}",id(),id()); let identifier=id();
            let namespace = args.get("memory_namespace").filter(|v| !v.is_null())
                .map(|v| v.as_str().ok_or_else(||Error::bad("memory_namespace must be a string")))
                .transpose()?;
            let namespace = namespace.map(scope::Namespace::parse).transpose().map_err(Error::bad)?;
            let namespace = namespace.as_ref().map(scope::Namespace::as_str);
            let requested_review = match args.get("self_review") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_bool().ok_or_else(||Error::bad("self_review must be a boolean"))?),
            };
            if namespace.is_none() && requested_review == Some(true) {
                return Err(Error::bad("self_review requires a private memory_namespace"));
            }
            let mut self_review = false;
            if let Some(namespace) = namespace {
                // Only the owner creates namespaces and mints keys in them:
                // namespaces have owner-only lifecycle operations (`stats`,
                // `export`, `import`, `delete`) and an immutable `self_review`
                // policy.
                if p.role != "owner" {
                    return Err(Error::denied());
                }
                // Admin operations span every namespace, so an admin role
                // (e.g. from an extension) cannot be bound to one namespace.
                let candidate = Principal::shared(workspace, "", "", role);
                if role_grants(db, &candidate, "admin")? {
                    return Err(Error::bad("An admin role cannot carry a memory_namespace"));
                }
                if let Some(existing) = one(db,
                    "SELECT self_review FROM am_memory_namespaces WHERE workspace_id=? AND name=?",
                    params![workspace,namespace])? {
                    self_review = existing["self_review"] == 1;
                    if requested_review.is_some_and(|wanted| wanted != self_review) {
                        return Err(Error::conflict("Namespace self_review policy is immutable"));
                    }
                } else {
                    self_review = requested_review.unwrap_or(false);
                    db.execute("INSERT INTO am_memory_namespaces(workspace_id,name,self_review,created_at) VALUES(?,?,?,?)",
                        params![workspace,namespace,i64::from(self_review),now()])?;
                    self.clear_last_read_coalesce(workspace, namespace);
                    require_namespace_reader(db)?;
                }
            }
            // A value that is not a timestamp string is refused, not taken as
            // "never expires".
            let expiry=match args.get("expires_at") {None|Some(Value::Null)=>None,Some(Value::String(value))=>Some(value.as_str()),Some(_)=>return Err(Error::bad("expires_at must be a timestamp string"))};
            if let Some(value)=expiry && graphicle_memory::temporal::instant(value).map_err(Error::bad)?<=chrono::Utc::now().fixed_offset() {return Err(Error::bad("Expiry must be in the future"));}
            db.execute("INSERT INTO credentials(id,workspace_id,capability_hash,role,label,created_at,expires_at,revoked_at,memory_namespace) VALUES (?,?,?,?,?,?,?,NULL,?)",params![identifier,workspace,graphicle_memory::text::sha256(token.as_bytes()),role,label,now(),expiry,namespace])?;
            Ok(json!({"id":identifier,"capability":token,"role":role,"label":label,"expires_at":expiry,"memory_namespace":namespace,"self_review":self_review}))
        })
    }
    pub fn revoke(&self, workspace: &str, token: &str, credential: &str) -> Result<Value> {
        self.authorized(workspace, token, "admin", |db, _| {
            revoke_credential(db, workspace, credential)
        })
    }
    /// Whether `token` matches an active workspace owner or unrevoked, unexpired
    /// workspace credential (returns `bool` only, exposing zero credential rows).
    pub fn verify_any_credential(&self, token: &str) -> Result<bool> {
        if token.is_empty() || token.len() > 512 {
            return Ok(false);
        }
        let hash = graphicle_memory::text::sha256(token.as_bytes());
        self.read(|db| {
            if one(
                db,
                "SELECT 1 AS ok FROM workspaces WHERE capability_hash=? LIMIT 1",
                [&hash],
            )?
            .is_some()
            {
                return Ok(true);
            }
            let Some(row) = one(
                db,
                "SELECT revoked_at,expires_at FROM credentials WHERE capability_hash=? LIMIT 1",
                [&hash],
            )?
            else {
                return Ok(false);
            };
            if !row["revoked_at"].is_null() {
                return Ok(false);
            }
            if let Some(expires_at) = row["expires_at"].as_str() {
                let expired = graphicle_memory::temporal::instant(expires_at)
                    .map_or(true, |ts| ts <= chrono::Utc::now().fixed_offset());
                if expired {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
    pub fn register(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"collect",|db,p| {
            let key=string(args,"project_key",200)?; let name=string(args,"name",150)?;
            if let Some(row)=one(db,"SELECT id FROM repo_projects WHERE workspace_id=? AND project_key=?",params![workspace,key])? {repo(db,p,s(&row,"id"))?;return Ok(json!({"id":row["id"],"replayed":true}));}
            let identifier=id();let stamp=now();
            db.execute("INSERT INTO repo_projects(id,workspace_id,project_key,name,created_at,updated_at) VALUES(?,?,?,?,?,?)",params![identifier,workspace,key,name,stamp,stamp])?;
            Ok(json!({"id":identifier,"replayed":false}))
        })
    }
    /// Mark a project as a PR scratch copy (`pr_scratch`): the
    /// project `graphicle pr` registers for a commit range. Linking skips it
    /// while another project exports its packages. Idempotent.
    pub fn mark_pr_scratch(&self, workspace: &str, token: &str, repository: &str) -> Result<Value> {
        self.authorized(workspace, token, "collect", |db, p| {
            let repository = repo(db, p, repository)?;
            db.execute(
                "INSERT INTO repo_project_roles(repository_id,role,created_at) VALUES(?,?,?) ON CONFLICT DO NOTHING",
                params![s(&repository, "id"), crate::graph_projection::PR_SCRATCH, now()],
            )?;
            Ok(json!({"id":repository["id"],"role":crate::graph_projection::PR_SCRATCH}))
        })
    }
    /// Start a sync (`sync.prepare`) with the snapshot's manifest,
    /// `[{path, sha256, bytes}]`. A request carries at most
    /// [`crate::limits::REQUEST_FILES`] entries, so a larger manifest comes in
    /// parts: every part but the last has `manifest_complete: false`, and the
    /// parts after the first name the `sync_id` the first one returned. The
    /// manifest is held to the project limits of whoever runs Graphicle
    /// ([`crate::limits`]); its last part returns the `snapshot` and the paths
    /// whose content is `missing`, or `replayed: true` for an unchanged tree.
    /// A failed request changes nothing; `sync.abort` drops an unfinished sync.
    pub fn sync_prepare(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let limits = self.limits()?;
        let manifest = args["manifest"]
            .as_array()
            .ok_or_else(|| Error::bad("Expected manifest"))?;
        if manifest.len() > crate::limits::REQUEST_FILES {
            return Err(Error::bad(
                "At most 5,000 manifest entries per request; send a larger manifest in parts with manifest_complete: false",
            ));
        }
        let complete = match args.get("manifest_complete") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(complete)) => *complete,
            Some(_) => return Err(Error::bad("Expected manifest_complete: true or false")),
        };
        let mut part = BTreeMap::new();
        for item in manifest {
            let name = path(string(item, "path", 1000)?)?;
            let sha = hash(string(item, "sha256", 64)?)?;
            let size = integer(item, "bytes", 0, limits.file_bytes)?;
            if part
                .insert(name.to_string(), json!({"sha256":sha,"bytes":size}))
                .is_some()
            {
                return Err(Error::bad("Duplicate source path"));
            }
        }
        let continued = match args.get("sync_id") {
            None | Some(Value::Null) => None,
            Some(_) => Some(string(args, "sync_id", 100)?),
        };
        let metadata = args.get("metadata").cloned().unwrap_or(json!({}));
        if !metadata.is_object() || metadata.to_string().len() > 65536 {
            return Err(Error::bad("Invalid bounded metadata"));
        }
        let limited = graphicle_memory::structure::limited_revision(&limits.analysis());
        self.authorized(workspace,token,"collect",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let identifier=s(&repository,"id");
            // Earlier parts' entries, the snapshot the sync started from, and its metadata.
            let (mut files,expected,metadata)=match continued {
                Some(sync_id)=>{
                    let sync=one(db,"SELECT * FROM repo_syncs WHERE repository_id=? AND id=?",params![identifier,sync_id])?.ok_or_else(||Error::bad("Sync not found"))?;
                    if s(&sync,"state")!="preparing" {return Err(Error::conflict("Sync is not waiting for more of its manifest"));}
                    (serde_json::from_str::<BTreeMap<String,Value>>(s(&sync,"manifest"))?,s(&sync,"expected_snapshot").to_string(),s(&sync,"metadata").to_string())
                }
                None=>{
                    if repository["snapshot"]!=args["expected_snapshot"] {return Err(Error::conflict("Repository changed during scanning"));}
                    (BTreeMap::new(),s(&repository,"snapshot").to_string(),metadata.to_string())
                }
            };
            for (name,item) in part {
                if files.insert(name,item).is_some() {return Err(Error::bad("Duplicate source path"));}
            }
            let bytes:usize=files.values().map(|item|item["bytes"].as_u64().unwrap_or(0) as usize).sum();
            if files.len()>limits.project_files || bytes>limits.project_bytes {
                return Err(crate::limits::project_refusal(files.len(),bytes,false,&limits));
            }
            let unfinished=|db:&Connection|->Result<()>{
                let count:i64=db.query_row("SELECT count(*) FROM repo_syncs WHERE repository_id=? AND state IN ('pending','preparing')",[identifier],|r|r.get(0))?;
                if count>=20{return Err(Error::conflict("Abort an unfinished sync before adding another"));}
                Ok(())
            };
            if !complete {
                let manifest=graphicle_memory::text::canonical(&json!(files));
                let sync_id=match continued {
                    Some(sync_id)=>{db.execute("UPDATE repo_syncs SET manifest=? WHERE id=?",params![manifest,sync_id])?;sync_id.to_string()}
                    None=>{unfinished(db)?;let sync_id=id();db.execute("INSERT INTO repo_syncs VALUES(?,?,?,?,?,?,?,?)",params![sync_id,identifier,expected,"",manifest,metadata,"preparing",now()])?;sync_id}
                };
                return Ok(json!({"sync_id":sync_id,"manifest_complete":false,"files":files.len()}));
            }
            if s(&repository,"snapshot")!=expected {return Err(Error::conflict("Repository changed during scanning"));}
            let files=json!(files);
            let snapshot=digest(&files);
            let outdated:i64=db.query_row("SELECT count(*) FROM repo_heads h LEFT JOIN repo_parses p ON p.repository_id=h.repository_id AND p.path=h.path AND p.sha256=h.sha256 WHERE h.repository_id=? AND (p.revision IS NULL OR p.revision NOT IN (?,?))",params![identifier,graphicle_memory::structure::REVISION,limited],|r|r.get(0))?;
            if s(&repository,"snapshot")==snapshot && outdated==0 {
                if let Some(sync_id)=continued {db.execute("DELETE FROM repo_syncs WHERE id=?",[sync_id])?;}
                // Identical tree, possibly a new commit identity: the existing
                // episode still gains the sha from this sync's metadata.
                let metadata:Value=serde_json::from_str(&metadata)?;
                let projection=crate::jobs::enqueue_projection(db,identifier,p,&snapshot,&metadata)?;
                return Ok(json!({"snapshot":snapshot,"sync_id":null,"missing":[],"replayed":true,"projection_job":projection}));
            }
            let mut existing = std::collections::HashMap::<String, i64>::new();
            {
                let mut stmt = db.prepare_cached(
                    "SELECT sha256,bytes FROM repo_objects WHERE repository_id=?",
                )?;
                let mut rows = stmt.query([identifier])?;
                while let Some(row) = rows.next()? {
                    existing.insert(row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
                }
            }
            let mut missing = Vec::new();
            for (name, item) in files.as_object().unwrap() {
                if existing.get(s(item, "sha256")).copied() != item["bytes"].as_i64() {
                    missing.push(name.clone());
                }
            }
            let manifest=graphicle_memory::text::canonical(&files);
            let sync_id=match continued {
                Some(sync_id)=>{db.execute("UPDATE repo_syncs SET snapshot=?,manifest=?,state='pending' WHERE id=?",params![snapshot,manifest,sync_id])?;sync_id.to_string()}
                None=>{unfinished(db)?;let sync_id=id();db.execute("INSERT INTO repo_syncs VALUES(?,?,?,?,?,?,?,?)",params![sync_id,identifier,expected,snapshot,manifest,metadata,"pending",now()])?;sync_id}
            };
            Ok(json!({"snapshot":snapshot,"sync_id":sync_id,"missing":missing,"replayed":false}))
        })
    }
    /// Send content for a pending sync (`sync.upload`): 1 to
    /// [`crate::limits::UPLOAD_FILES`] files whose text matches the manifest,
    /// at most [`crate::limits::REQUEST_BYTES`] of text unless it is one file.
    pub fn sync_upload(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let limits = self.limits()?;
        self.authorized(workspace, token, "collect", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            let identifier = s(&repository, "id");
            let sync = one(
                db,
                "SELECT * FROM repo_syncs WHERE repository_id=? AND id=?",
                params![identifier, string(args, "sync_id", 100)?],
            )?
            .ok_or_else(|| Error::bad("Sync not found"))?;
            if s(&sync, "state") != "pending" {
                return Err(Error::conflict("Sync is not pending"));
            }
            let manifest: Value = serde_json::from_str(s(&sync, "manifest"))?;
            let files = args["files"]
                .as_array()
                .filter(|v| !v.is_empty() && v.len() <= crate::limits::UPLOAD_FILES)
                .ok_or_else(|| Error::bad("Upload 1–1,000 files"))?;
            let mut accepted = Vec::with_capacity(files.len());
            let mut to_insert: Vec<(String, &str)> = Vec::new();
            let mut seen_shas = std::collections::HashSet::<String>::new();
            let mut sent = 0usize;
            for file in files {
                let name = path(string(file, "path", 1000)?)?;
                let content = file["content"]
                    .as_str()
                    .filter(|v| v.len() <= limits.file_bytes && !v.contains('\0'))
                    .ok_or_else(|| Error::bad("Invalid source text"))?;
                sent += content.len();
                if files.len() > 1 && sent > crate::limits::REQUEST_BYTES {
                    return Err(Error::bad(
                        "Upload at most 64 MiB of text per request, or a single file",
                    ));
                }
                let sha = graphicle_memory::text::sha256(content.as_bytes());
                if s(&manifest[name], "sha256") != sha
                    || manifest[name]["bytes"].as_u64() != Some(content.len() as u64)
                {
                    return Err(Error::conflict("Source does not match its manifest"));
                }
                if seen_shas.insert(sha.clone()) {
                    to_insert.push((sha, content));
                }
                accepted.push(name.to_string());
            }
            let mut batch = db.batch("INSERT INTO repo_objects VALUES", 4, " ON CONFLICT DO NOTHING");
            let mut buffered_bytes = 0usize;
            for (sha, content) in to_insert {
                if buffered_bytes > 0 && buffered_bytes + content.len() > SYNC_BATCH_BYTES {
                    batch.flush()?;
                    buffered_bytes = 0;
                }
                buffered_bytes += content.len();
                batch.push(params![identifier, sha, content, content.len()])?;
                if buffered_bytes >= SYNC_BATCH_BYTES {
                    batch.flush()?;
                    buffered_bytes = 0;
                }
            }
            batch.flush()?;
            let bytes: i64 = db.query_row(
                "SELECT coalesce(sum(bytes),0) FROM repo_objects WHERE repository_id=?",
                [identifier],
                |r| r.get(0),
            )?;
            let retained = limits.retained_bytes();
            if usize::try_from(bytes).unwrap_or(usize::MAX) > retained {
                return Err(Error::bad(format!(
                    "Retained sources exceed {}, earlier versions included; prune earlier versions with storage.prune, or raise limits.project_bytes",
                    crate::limits::size(retained)
                )));
            }
            Ok(json!({"accepted":accepted,"snapshot_activated":false}))
        })
    }
    /// Activate a pending sync's snapshot (`sync.commit`). New content is
    /// analysed and chunked in batches outside the write lock; those rows are
    /// keyed by content, so they stay invisible until the heads move in the
    /// last transaction, and a commit that fails before it changes nothing a
    /// reader sees. Analysis limits never fail it: a file past one is listed
    /// under `limited`, and a file whose analysis fails under `skipped`, both
    /// still searchable as text. Storage, integrity and authorization errors
    /// fail it.
    pub fn sync_commit(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        if crate::db::read_only() {
            return Err(crate::db::Error::Other(crate::db::READ_ONLY_REFUSAL.into()).into());
        }
        let limits = self.limits()?;
        let analysis_limits = limits.analysis_request();
        let limited = graphicle_memory::structure::limited_revision(&limits.analysis());
        let current = [graphicle_memory::structure::REVISION, limited.as_str()];
        // Plan the commit on a read-only snapshot (zero write lock, 3 set
        // queries instead of 3×N per-file lookups).
        let (sync, documents) = self.authorized_read(workspace, token, "collect", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            let sync = one(
                db,
                "SELECT * FROM repo_syncs WHERE repository_id=? AND id=?",
                params![s(&repository, "id"), string(args, "sync_id", 100)?],
            )?
            .ok_or_else(|| Error::bad("Sync not found"))?;
            match s(&sync, "state") {
                "aborted" => return Err(Error::conflict("Sync was aborted")),
                "preparing" => {
                    return Err(Error::conflict(
                        "Send the rest of the manifest before committing",
                    ));
                }
                _ => {}
            }
            let manifest: Value = serde_json::from_str(s(&sync, "manifest"))?;
            let identifier = s(&repository, "id");
            let mut objects = std::collections::HashSet::<String>::new();
            {
                let mut stmt = db.prepare_cached(
                    "SELECT sha256 FROM repo_objects WHERE repository_id=?",
                )?;
                let mut rows = stmt.query([identifier])?;
                while let Some(row) = rows.next()? {
                    objects.insert(row.get::<_, String>(0)?);
                }
            }
            let mut parsed = std::collections::HashSet::<(String, String)>::new();
            {
                let mut stmt = db.prepare_cached(
                    "SELECT path,sha256 FROM repo_parses WHERE repository_id=? AND revision IN (?,?)",
                )?;
                let mut rows = stmt.query(params![identifier, current[0], current[1]])?;
                while let Some(row) = rows.next()? {
                    parsed.insert((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
                }
            }
            let mut chunked = std::collections::HashSet::<(String, String)>::new();
            {
                let mut stmt = db.prepare_cached(
                    "SELECT DISTINCT path,sha256 FROM repo_chunks WHERE repository_id=?",
                )?;
                let mut rows = stmt.query([identifier])?;
                while let Some(row) = rows.next()? {
                    chunked.insert((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
                }
            }
            // Analysis and chunking are pure functions of `(path, content)`
            // and keyed by `(path, sha256)` in their tables, so an object
            // whose rows already exist at the current revision is carried
            // over; only new content is verified, loaded and parsed.
            let mut documents: Vec<SyncDocument> = Vec::new();
            for (path, item) in manifest
                .as_object()
                .ok_or_else(|| Error::bad("Invalid stored manifest"))?
            {
                let sha = s(item, "sha256");
                if !objects.contains(sha) {
                    return Err(Error::conflict("Upload missing sources before committing"));
                }
                let key = (path.clone(), sha.to_string());
                let analyzed = parsed.contains(&key);
                let has_chunks = chunked.contains(&key);
                documents.push(SyncDocument {
                    path: key.0,
                    sha: key.1,
                    bytes: item["bytes"].as_u64().unwrap_or(0) as usize,
                    analyze: !analyzed,
                    chunk: !has_chunks,
                });
            }
            Ok((sync, documents))
        })?;
        let work: Vec<&SyncDocument> = documents.iter().filter(|d| d.analyze || d.chunk).collect();
        let mut start = 0;
        while start < work.len() {
            let mut end = start;
            let mut planned_bytes = 0usize;
            while end < work.len()
                && end - start < COMMIT_BATCH_FILES
                && (end == start || planned_bytes < crate::limits::REQUEST_BYTES)
            {
                planned_bytes += work[end].bytes;
                end += 1;
            }
            let batch = &work[start..end];
            // Load a batch in batched queries (integrity checked), then
            // analyse and chunk it without holding the write lock.
            let contents = self.authorized_read(workspace, token, "collect", |db, p| {
                let repository = repo(db, p, string(args, "repository_id", 100)?)?;
                let identifier = s(&repository, "id");
                let shas: Vec<&str> = batch.iter().map(|d| d.sha.as_str()).collect();
                let loaded = blobs_batch(db, identifier, &shas)?;
                let mut contents = Vec::with_capacity(batch.len());
                for document in batch {
                    let content = loaded.get(&document.sha).ok_or_else(|| {
                        Error::conflict("Upload missing sources before committing")
                    })?;
                    if graphicle_memory::text::sha256(content.as_bytes()) != document.sha {
                        return Err(Error::bad("Source integrity check failed"));
                    }
                    contents.push(content.clone());
                }
                Ok(contents)
            })?;
            let rows: Vec<_> = batch
                .iter()
                .zip(&contents)
                .map(|(document, content)| -> Result<_> {
                    let analysis = if document.analyze {
                        Some(analysis_row(
                            &document.path,
                            content,
                            &analysis_limits,
                            current,
                        )?)
                    } else {
                        None
                    };
                    let chunks = if document.chunk {
                        // A file that cannot be cut is stored without its
                        // search chunks; the others of the sync are not lost.
                        crate::jobs::contained("Cutting a file", || {
                            Ok(chunk_rows(&document.path, content))
                        })
                        .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    Ok((analysis, chunks))
                })
                .collect::<Result<_>>()?;
            drop(contents);
            self.authorized(workspace, token, "collect", |db, p| {
                let repository = repo(db, p, string(args, "repository_id", 100)?)?;
                let identifier = s(&repository, "id");
                let state: String = db.query_row(
                    "SELECT state FROM repo_syncs WHERE id=? AND repository_id=?",
                    params![s(&sync, "id"), identifier],
                    |r| r.get(0),
                )?;
                if state == "aborted" {
                    return Err(Error::conflict("Sync was aborted"));
                }
                let mut insert_parse = db.batch(
                    "INSERT INTO repo_parses VALUES",
                    5,
                    " ON CONFLICT(repository_id,path,sha256) DO UPDATE SET revision=excluded.revision,data=excluded.data",
                );
                let mut parse_bytes = 0usize;
                for (document, (analysis, _)) in batch.iter().zip(&rows) {
                    if let Some((revision, analysis)) = analysis {
                        if parse_bytes > 0 && parse_bytes + analysis.len() > SYNC_BATCH_BYTES {
                            insert_parse.flush()?;
                            parse_bytes = 0;
                        }
                        parse_bytes += analysis.len();
                        insert_parse.push(params![
                            identifier,
                            document.path,
                            document.sha,
                            revision,
                            analysis
                        ])?;
                        if parse_bytes >= SYNC_BATCH_BYTES {
                            insert_parse.flush()?;
                            parse_bytes = 0;
                        }
                    }
                }
                insert_parse.flush()?;
                let mut insert_chunk = db.batch(
                    "INSERT INTO repo_chunks(repository_id,path,sha256,line,end_line,index_text) VALUES",
                    6,
                    " ON CONFLICT DO NOTHING",
                );
                let mut chunk_bytes = 0usize;
                for (document, (_, chunks)) in batch.iter().zip(&rows) {
                    for (line, end_line, text) in chunks {
                        if chunk_bytes > 0 && chunk_bytes + text.len() > SYNC_BATCH_BYTES {
                            insert_chunk.flush()?;
                            chunk_bytes = 0;
                        }
                        chunk_bytes += text.len();
                        insert_chunk.push(params![
                            identifier,
                            document.path,
                            document.sha,
                            line,
                            end_line,
                            text
                        ])?;
                        if chunk_bytes >= SYNC_BATCH_BYTES {
                            insert_chunk.flush()?;
                            chunk_bytes = 0;
                        }
                    }
                }
                insert_chunk.flush()?;
                Ok(())
            })?;
            start = end;
        }
        self.authorized(workspace,token,"collect",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;let identifier=s(&repository,"id");
            let state:String=db.query_row("SELECT state FROM repo_syncs WHERE id=? AND repository_id=?",params![s(&sync,"id"),identifier],|r|r.get(0))?;
            if state=="complete" {return Ok(json!({"snapshot":sync["snapshot"],"current_snapshot":repository["snapshot"],"replayed":true}));}
            if state!="pending" || repository["snapshot"]!=sync["expected_snapshot"] {return Err(Error::conflict("A newer sync finished first"));}
            let before=heads(db,identifier)?;
            let changed:Vec<String>=documents.iter().filter(|d|before.get(&d.path)!=Some(&d.sha)).map(|d|d.path.clone()).collect();
            let present:BTreeSet<&str>=documents.iter().map(|d|d.path.as_str()).collect();
            let removed:Vec<_>=before.keys().filter(|path|!present.contains(path.as_str())).cloned().collect();
            db.execute("DELETE FROM repo_heads WHERE repository_id=?",[identifier])?;
            let mut insert_head=db.batch("INSERT INTO repo_heads VALUES",3,"");
            for document in &documents {insert_head.push(params![identifier,document.path,document.sha])?;}
            insert_head.flush()?;
            db.execute("INSERT INTO repo_snapshots VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",params![identifier,s(&sync,"snapshot"),s(&sync,"manifest"),s(&sync,"metadata"),now()])?;
            db.execute("UPDATE repo_projects SET snapshot=?,generation=generation+1,metadata=?,updated_at=? WHERE id=?",params![s(&sync,"snapshot"),s(&sync,"metadata"),now(),identifier])?;
            db.execute("UPDATE repo_syncs SET state='complete' WHERE id=?",[s(&sync,"id")])?;
            invalidate(db,identifier)?;
            let affected:Vec<String>=changed.iter().chain(&removed).cloned().collect();
            crate::invalidation::files_changed(db,&p.workspace,identifier,&affected,"repository_commit")?;
            let observer_sources:Vec<String>=affected.iter().map(|path|format!("file:{path}")).collect();
            crate::observer::forget_sources(db,&p.workspace,identifier,&observer_sources)?;
            let changed_paths:BTreeSet<&str>=changed.iter().map(String::as_str).collect();
            let changed_docs:Vec<(&str,&str)>=documents.iter().filter(|d|changed_paths.contains(d.path.as_str())).map(|d|(d.path.as_str(),d.sha.as_str())).collect();
            crate::invalidation::record_repository_file_chunks(db,&p.workspace,identifier,&changed_docs)?;
            for path in &removed {crate::invalidation::record_file_chunks(db,&p.workspace,identifier,path,"")?;}
            // Every chunk is that of a current file now. Releases up to 0.1.28 left the markers of chunks that an edit moved or removed.
            crate::invalidation::clear_stale_prefix(db,&p.workspace,crate::invalidation::CHUNK,&format!("{identifier}:"))?;
            event(db,identifier,"synced",json!({"snapshot":sync["snapshot"],"changed":changed,"removed":removed}))?;
            // Every commit yields a graph episode labelled with its commit identity.
            let metadata:Value=serde_json::from_str(s(&sync,"metadata")).unwrap_or(Value::Null);
            let projection=crate::jobs::enqueue_projection(db,identifier,p,s(&sync,"snapshot"),&metadata)?;
            // A head set that was already projected (a file edited, then restored) gets no new projection to clear the markers above.
            crate::graph_projection::clear_stale_when_current(db,identifier)?;
            let mut result=json!({"snapshot":sync["snapshot"],"changed":changed,"removed":removed,"files":documents.len(),"replayed":false,"projection_job":projection});
            let (limited,skipped)=analysis_report(db,identifier)?;
            if !limited.is_empty() {result["limited"]=json!(limited);}
            if !skipped.is_empty() {result["skipped"]=json!(skipped);}
            Ok(result)
        })
    }
}

/// Connector documents whose sharing policy names `credential` exactly: an
/// entry of the document's ACL credential list, or a provider-side principal
/// (`am_source_permissions`) that maps to one of the credential's verified
/// provider identities (of the kind's identity provider,
/// `connectors::identity_provider`). Both are joins on the identifier, never
/// text search over the JSON, so `cred-a` does not match `cred-ab`.
pub fn credential_sources(
    db: &Connection,
    workspace: &str,
    credential: &str,
) -> Result<Vec<String>> {
    let mut sources = BTreeSet::new();
    for row in rows(
        db,
        "SELECT d.connector_id,d.id FROM am_connector_docs d \
         JOIN am_connectors c ON c.id=d.connector_id \
         JOIN repo_projects r ON r.id=c.repository_id \
         CROSS JOIN json_each(d.acl,'$.credentials') reader \
         WHERE r.workspace_id=? AND d.present=1 AND reader.value=?",
        params![workspace, credential],
    )? {
        sources.insert(crate::invalidation::connector_document_id(
            s(&row, "connector_id"),
            s(&row, "id"),
        ));
    }
    for row in rows(
        db,
        "SELECT DISTINCT d.connector_id,d.id FROM am_connector_docs d \
         JOIN am_connectors c ON c.id=d.connector_id \
         JOIN repo_projects r ON r.id=c.repository_id \
         JOIN am_source_permissions p ON p.connector_id=d.connector_id AND p.source_id=d.id \
         CROSS JOIN json_each(p.principals) grant_ \
         JOIN am_provider_identities i ON i.workspace_id=r.workspace_id AND i.provider=coalesce(json_extract(?,'$.\"'||c.kind||'\"'),c.kind) AND i.credential_id=? \
         LEFT JOIN am_provider_emails e ON e.workspace_id=i.workspace_id AND e.provider=i.provider AND e.external_id=i.external_id \
         LEFT JOIN am_oauth_accounts o ON o.workspace_id=i.workspace_id AND o.provider=i.provider AND o.external_id=i.external_id AND o.state='active' \
         WHERE r.workspace_id=? AND d.present=1 AND ( \
            (json_extract(grant_.value,'$.type')='user' AND json_extract(grant_.value,'$.id')=i.external_id) OR \
            (json_extract(grant_.value,'$.type')='email' AND coalesce(json_extract(grant_.value,'$.email'),'')!='' \
             AND lower(json_extract(grant_.value,'$.email')) IN (lower(coalesce(e.email,'')),lower(coalesce(o.email,'')))) OR \
            (json_extract(grant_.value,'$.type')='domain' AND coalesce(json_extract(grant_.value,'$.domain'),'')!='' AND ( \
             (instr(coalesce(e.email,''),'@')>0 AND lower(substr(coalesce(e.email,''),CAST(instr(coalesce(e.email,''),'@')+1 AS INTEGER)))=lower(json_extract(grant_.value,'$.domain'))) OR \
             (instr(coalesce(o.email,''),'@')>0 AND lower(substr(coalesce(o.email,''),CAST(instr(coalesce(o.email,''),'@')+1 AS INTEGER)))=lower(json_extract(grant_.value,'$.domain'))))))",
        params![
            crate::connectors::identity_providers().to_string(),
            credential,
            workspace
        ],
    )? {
        sources.insert(crate::invalidation::connector_document_id(
            s(&row, "connector_id"),
            s(&row, "id"),
        ));
    }
    Ok(sources.into_iter().collect())
}

/// Revoke `credential` of `workspace` ([`Store::revoke`]; also every key of a
/// deleted memory namespace).
pub(crate) fn revoke_credential(
    db: &Connection,
    workspace: &str,
    credential: &str,
) -> Result<Value> {
    if db.execute(
        "UPDATE credentials SET revoked_at=? WHERE id=? AND workspace_id=?",
        params![now(), credential, workspace],
    )? != 1
    {
        return Err(Error::bad("Credential not found"));
    }
    // A member linked to the credential is deactivated too, on any
    // store that has the team tables, so the revocation holds in
    // every edition that opens the store.
    crate::store_compat::credential_revoked(db, workspace, credential)?;
    crate::extension::installed().credential_revoked(db, workspace, credential)?;
    // The links between projects are the whole workspace's, and one job
    // answers everybody's request for them: it goes on under the owner's key.
    db.execute(
        "UPDATE am_jobs SET principal_hash=(SELECT capability_hash FROM workspaces WHERE id=?1),state='queued',lease_token=NULL,lease_until=NULL,updated_at=?2 \
         WHERE kind='link' AND memory_namespace IS NULL AND state IN ('queued','retry','running') \
         AND principal_hash IN (SELECT capability_hash FROM credentials WHERE id=?3)",
        params![workspace, now(), credential],
    )?;
    // A queued job never retains the authority of a revoked credential.
    db.execute("UPDATE am_jobs SET state='cancelled',updated_at=? WHERE principal_hash IN (SELECT capability_hash FROM credentials WHERE id=?) AND state IN ('queued','retry','running')",params![now(),credential])?;
    // Cached answers produced under the revoked credential are no longer current.
    let (hash, memory_namespace): (String, Option<String>) = db.query_row(
        "SELECT capability_hash,memory_namespace FROM credentials WHERE id=? AND workspace_id=?",
        params![credential, workspace],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // If the credential belongs to a private memory namespace, acquire `FOR
    // UPDATE` on `am_memory_namespaces` so any in-flight `authorized_row_locked`
    // writer in that namespace finishes before revocation commits (and any
    // blocked writer fails its post-lock `authorize_hash` check).
    if let Some(ns) = memory_namespace.as_deref() {
        lock_namespace_for_erase(db, workspace, ns)?;
    }
    let revoked_sources = credential_sources(db, workspace, credential)?;
    crate::invalidation::permissions_changed(
        db,
        workspace,
        Some(&hash),
        &revoked_sources,
        "credential_revoked",
    )?;
    Ok(json!({"revoked":true,"sources":revoked_sources}))
}

/// The store format this program reads ([`require_reader`]). Format 1 is
/// Graphicle 0.1.3's: the first program that checks the format when it opens
/// a store, and one that honours the `credential_requirements` contract
/// ([`required_capabilities`]). Format 2 is Graphicle 0.1.24's: memory
/// namespaces ([`require_namespace_reader`]).
pub const READER_FORMAT: i64 = 2;

/// The first release that reads store format 2.
pub(crate) const NAMESPACE_READER_VERSION: &str = "0.1.24";

/// Recorded by every open of a store, as soon as its tables carry the
/// `memory_namespace` column, whether or not a namespace was ever made.
/// Releases before 0.1.24 insert into several of those tables without naming
/// their columns (`INSERT INTO repo_memories VALUES(?,...)`, credentials,
/// claims, entities, model calls and caches), which SQLite refuses once a
/// table has one more column: they would open the store and fail at their
/// first save. With this record they refuse to open it instead (from 0.1.3
/// on, [`check_reader`]). Once a store has a namespace, an older program
/// would also read a namespaced key as an ordinary key of its role and
/// namespaced memory as shared. So the upgrade is one-way, on both engines:
/// go back to an earlier release only with a backup taken before.
pub(crate) fn require_namespace_reader(db: &Connection) -> Result<()> {
    require_reader(db, "memory_namespaces", 2, NAMESPACE_READER_VERSION)
}

/// The formats a store requires of the programs that open it, by reason.
const READERS: &str = "CREATE TABLE IF NOT EXISTS store_readers (
 reason TEXT PRIMARY KEY, format INTEGER NOT NULL, version TEXT NOT NULL,
 updated_at TEXT NOT NULL);";

/// PostgreSQL stores record the schema digest they were migrated to, so
/// that opening one at this program's schema changes nothing.
const STORE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS store_schema (
 id BIGINT PRIMARY KEY CHECK (id = 1), digest TEXT NOT NULL, version TEXT NOT NULL,
 tables BIGINT NOT NULL DEFAULT 0, updated_at TEXT NOT NULL);";

/// Record, under `reason`, that a program must read store format `format`
/// (first released in Graphicle `version`) to honour what this store holds,
/// for example restrictions an older program would not enforce. From
/// Graphicle 0.1.3 on, a program that reads only an older format refuses to
/// open the store ([`Store::open`]) instead of ignoring them; programs before
/// 0.1.3 do not check. Writes only when the record changes.
pub fn require_reader(db: &Connection, reason: &str, format: i64, version: &str) -> Result<()> {
    let current: Option<(i64, String)> = db
        .query_row(
            "SELECT format,version FROM store_readers WHERE reason=?",
            [reason],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if current
        .as_ref()
        .is_some_and(|(f, v)| *f == format && v == version)
    {
        return Ok(());
    }
    db.execute(
        "INSERT INTO store_readers(reason,format,version,updated_at) VALUES(?,?,?,?)
         ON CONFLICT(reason) DO UPDATE SET format=excluded.format,version=excluded.version,updated_at=excluded.updated_at",
        params![reason, format, version, now()],
    )?;
    Ok(())
}

/// Whether `store_readers` already records the format-2 namespace marker.
fn namespace_reader_recorded(db: &Connection) -> Result<bool> {
    if !table_exists(db, "store_readers")? {
        return Ok(false);
    }
    let format: Option<i64> = db
        .query_row(
            "SELECT format FROM store_readers WHERE reason='memory_namespaces'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(format.is_some_and(|f| f >= 2))
}

/// Whether `db` has the complete namespace schema (format-2 reader record,
/// `am_memory_namespaces`, and `memory_namespace` on `credentials` and every
/// present table of [`crate::memory_scope::TABLES`]). Checked by
/// [`Store::open_read_only`] so an un-upgraded or partially migrated store is
/// refused at open instead of failing mid-query with `no such column`.
fn namespace_schema_ready(db: &Connection) -> Result<bool> {
    if !namespace_reader_recorded(db)?
        || !table_exists(db, "am_memory_namespaces")?
        || !column_exists(db, "credentials", "memory_namespace")?
    {
        return Ok(false);
    }
    for &(table, _) in crate::memory_scope::TABLES {
        if table_exists(db, table)? && !column_exists(db, table, "memory_namespace")? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Refuse a store that requires a newer store format than this program reads
/// ([`require_reader`]).
fn check_reader(db: &Connection) -> Result<()> {
    if !table_exists(db, "store_readers")? {
        return Ok(());
    }
    let needed: Option<(i64, String)> = db
        .query_row(
            "SELECT format,version FROM store_readers ORDER BY format DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    check_reader_format(needed)
}

/// [`check_reader`] of the newest format a store's `store_readers` asks
/// for, with the version that first read it (also `import-sqlite`'s check
/// of the SQLite file it copies).
pub(crate) fn check_reader_format(needed: Option<(i64, String)>) -> Result<()> {
    match needed {
        Some((format, version)) if format > READER_FORMAT => Err(Error::bad(format!(
            "This store needs Graphicle {version} or newer (store format {format}); this is Graphicle {} (store format {READER_FORMAT}). Open it with Graphicle {version} or newer.",
            env!("CARGO_PKG_VERSION")
        ))),
        _ => Ok(()),
    }
}

/// Additive column migration for tables created by an earlier schema:
/// `CREATE TABLE IF NOT EXISTS` never alters an existing table, so a column
/// added later is appended here when `pragma_table_info` lacks it.
pub fn ensure_column(db: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    if db.engine() == crate::db::Engine::Sqlite {
        if !column_exists(db, table, column)? {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"))?;
        }
        return Ok(());
    }
    if !column_exists(db, table, column)? {
        db.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {column} {}",
            column_type(ddl)
        ))?;
    }
    Ok(())
}

/// A column definition written for SQLite in PostgreSQL's types (64-bit
/// integers, doubles, bytes), as the schema files use.
pub fn column_type(ddl: &str) -> String {
    let mut out = Vec::new();
    for word in ddl.split(' ') {
        out.push(match word.to_ascii_uppercase().as_str() {
            "INTEGER" => "BIGINT",
            "REAL" => "DOUBLE PRECISION",
            "BLOB" => "BYTEA",
            _ => word,
        });
    }
    out.join(" ")
}

/// Whether the store has table `name` (SQLite's `sqlite_master` lookup).
pub fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    if db.engine() == crate::db::Engine::Sqlite {
        return Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name=?)",
            [name],
            |r| r.get(0),
        )?);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema=current_schema() AND table_name=?)",
        [name],
        |r| r.get(0),
    )?)
}

/// Whether table `table` of the store has column `column`.
pub fn column_exists(db: &Connection, table: &str, column: &str) -> Result<bool> {
    if db.engine() == crate::db::Engine::Sqlite {
        return Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
            params![table, column],
            |r| r.get(0),
        )?);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=? AND column_name=?)",
        params![table, column],
        |r| r.get(0),
    )?)
}

/// The columns of `table`: `(name, type, primary-key position or 0)`, in
/// order (SQLite's `pragma_table_info`). Types are PostgreSQL's names in
/// SQLite's words where the store uses them (`INTEGER`, `TEXT`, `REAL`,
/// `BLOB`).
pub fn table_columns(db: &Connection, table: &str) -> Result<Vec<(String, String, i64)>> {
    if db.engine() == crate::db::Engine::Sqlite {
        let mut statement = db.prepare_cached("SELECT name,type,pk FROM pragma_table_info(?)")?;
        let rows = statement.query_map([table], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        return Ok(rows.collect::<std::result::Result<_, _>>()?);
    }
    let mut statement = db.prepare_cached(
        "SELECT c.column_name, c.data_type,
                coalesce((SELECT k.ordinal_position FROM information_schema.table_constraints t
                          JOIN information_schema.key_column_usage k ON k.constraint_name=t.constraint_name AND k.table_schema=t.table_schema AND k.table_name=t.table_name
                          WHERE t.table_schema=c.table_schema AND t.table_name=c.table_name AND t.constraint_type='PRIMARY KEY' AND k.column_name=c.column_name),0)
         FROM information_schema.columns c WHERE c.table_schema=current_schema() AND c.table_name=? ORDER BY c.ordinal_position",
    )?;
    let rows = statement.query_map([table], |r| {
        let kind: String = r.get(1)?;
        let kind = match kind.as_str() {
            "bigint" | "integer" | "smallint" => "INTEGER",
            "double precision" | "real" => "REAL",
            "bytea" => "BLOB",
            _ => "TEXT",
        };
        Ok((
            r.get::<_, String>(0)?,
            kind.to_string(),
            r.get::<_, i64>(2)?,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// [`table_columns`] as rows `{name, type, pk}`, the shape SQLite's
/// `pragma_table_info` had. The hidden `rowid` is left out, as SQLite left
/// it out.
pub fn table_info(db: &Connection, table: &str) -> Result<Vec<Value>> {
    Ok(table_columns(db, table)?
        .into_iter()
        .filter(|(name, _, _)| name != "rowid")
        .map(|(name, kind, pk)| json!({"name":name,"type":kind,"pk":pk}))
        .collect())
}

/// The store's tables, by name.
pub fn tables(db: &Connection) -> Result<Vec<String>> {
    if db.engine() == crate::db::Engine::Sqlite {
        let mut statement = db.prepare_cached(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
        return Ok(rows.collect::<std::result::Result<_, _>>()?);
    }
    let mut statement = db.prepare_cached(
        "SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema() AND table_type='BASE TABLE' ORDER BY table_name",
    )?;
    let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The digest of the schema this program creates: a store recorded at it
/// needs no migration ([`Store::open`]).
fn schema_digest() -> String {
    let mut text = String::from(env!("CARGO_PKG_VERSION"));
    for part in [
        include_str!("functions.sql"),
        READERS,
        include_str!("schema.sql"),
        include_str!("workflow_schema.sql"),
        include_str!("expansion_schema.sql"),
        include_str!("projection_schema.sql"),
        include_str!("temporal_schema.sql"),
        include_str!("product_schema.sql"),
        crate::work_state::SCHEMA,
        POSTGRES_PARENTS,
    ] {
        text.push_str(part);
    }
    for name in crate::extension::installed().names() {
        text.push_str(name);
    }
    graphicle_memory::text::sha256(text.as_bytes())
}

/// Whether opening the store has nothing to migrate: it records this
/// program's schema digest, still has the tables it had then, and no data
/// migration has work to do (documents' links to relink after a rules
/// change, projects of earlier `graphicle pr` runs to mark, captured turns
/// to redact again). Otherwise
/// [`migrate_pool`] runs every migration, as each open did with SQLite.
fn schema_current(db: &Connection, digest: &str) -> Result<bool> {
    if !table_exists(db, "store_schema")? {
        return Ok(false);
    }
    let recorded: Option<(String, i64)> = db
        .query_row(
            "SELECT digest,tables FROM store_schema WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((recorded, count)) = recorded else {
        return Ok(false);
    };
    if recorded != digest || count != tables(db)?.len() as i64 {
        return Ok(false);
    }
    if !namespace_reader_recorded(db)? {
        return Ok(false);
    }
    Ok(!crate::doc_links::relink_pending(db)?
        && !crate::graph_projection::legacy_pr_projects_pending(db)?
        && !crate::capture::redaction_pending(db)?)
}
/// The credential row an extension gave for a session
/// ([`crate::extension::Extension::session_credential`]), with the memory
/// namespace of the credential it names when the row says nothing of one: a
/// session of a namespaced credential is never taken for one of shared
/// memory because a field was left out.
fn with_namespace(db: &Connection, workspace: &str, mut row: Value) -> Result<Value> {
    if row.get("memory_namespace").is_none()
        && let Some(stored) = one(
            db,
            "SELECT c.memory_namespace, n.self_review FROM credentials c
             LEFT JOIN am_memory_namespaces n
                    ON n.workspace_id=c.workspace_id AND n.name=c.memory_namespace
             WHERE c.workspace_id=? AND c.id=?",
            params![workspace, s(&row, "id")],
        )?
    {
        for field in ["memory_namespace", "self_review"] {
            row[field] = stored[field].clone();
        }
    }
    Ok(row)
}

/// The principal `hash` authenticates in `workspace`, whatever its role
/// grants: the owner capability, a usable workspace credential (not revoked,
/// expired or refused by its member's sign-in rules or the store's
/// credential requirements), or a token an installed extension knows, such as
/// a browser session. No permission is checked: admission and metering resolve their
/// caller with this, so a credential is checked and counted whichever
/// permissions its role holds ([`authorize_hash`] checks one).
pub fn authenticate_hash(db: &Connection, workspace: &str, hash: &str) -> Result<Principal> {
    let owner: String = db
        .query_row(
            "SELECT capability_hash FROM workspaces WHERE id=?",
            [workspace],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(Error::denied)?;
    let principal = if owner.as_bytes().ct_eq(hash.as_bytes()).into() {
        Principal::shared(workspace, "owner", hash, "owner")
    } else {
        let row = match one(
            db,
            "SELECT c.id,c.role,c.expires_at,c.revoked_at,c.capability_hash,
                    c.memory_namespace, n.self_review FROM credentials c
             LEFT JOIN am_memory_namespaces n
                    ON n.workspace_id=c.workspace_id AND n.name=c.memory_namespace
             WHERE c.workspace_id=? AND c.capability_hash=?",
            params![workspace, hash],
        )? {
            Some(row) => row,
            // Not a workspace credential: an installed extension may know the
            // token, such as a browser session.
            None => with_namespace(
                db,
                workspace,
                crate::extension::installed()
                    .session_credential(db, workspace, hash)?
                    .ok_or_else(Error::denied)?,
            )?,
        };
        if !row["revoked_at"].is_null() {
            return Err(Error::denied());
        }
        // A member's credential follows the member and team sign-in on any
        // store that has the team tables, whichever edition reads it, and a
        // credential the store requires capabilities for needs a program
        // that has them ([`required_capabilities`]).
        if !crate::store_compat::credential_allowed(db, s(&row, "id"))?
            || !crate::extension::installed().credential_allowed(db, s(&row, "id"))?
            || !requirements_met(db, s(&row, "id"))?
        {
            return Err(Error::denied());
        }
        if let Some(expiry) = row["expires_at"].as_str()
            && graphicle_memory::temporal::instant(expiry).map_err(Error::bad)?
                <= chrono::Utc::now().fixed_offset()
        {
            return Err(Error::denied());
        }
        Principal {
            workspace: workspace.into(),
            hash: s(&row, "capability_hash").into(),
            credential: s(&row, "id").into(),
            role: s(&row, "role").into(),
            scope: match row["memory_namespace"].as_str() {
                None => scope::MemoryScope::shared(),
                // A stored name that no longer parses is refused, never read
                // as shared.
                Some(name) => scope::MemoryScope::private(
                    scope::Namespace::parse(name).map_err(|_| Error::denied())?,
                ),
            },
            self_review: row["self_review"] == 1 || row["self_review"] == true,
        }
    };
    Ok(principal)
}
/// The principal `hash` authenticates in `workspace` ([`authenticate_hash`]),
/// once its role grants `permission` and every installed extension allows it.
pub fn authorize_hash(
    db: &Connection,
    workspace: &str,
    hash: &str,
    permission: &str,
) -> Result<Principal> {
    let principal = authenticate_hash(db, workspace, hash)?;
    if !role_grants(db, &principal, permission)? {
        return Err(Error::denied());
    }
    extensions_allow(db, &principal, permission)?;
    Ok(principal)
}
/// Whether the role of `p` grants `permission`: a core role as
/// [`Principal::permits`] says, and a role the core does not define only as
/// the installed extension that defines it says (`Extension::role_permits`).
pub fn role_grants(db: &Connection, p: &Principal, permission: &str) -> Result<bool> {
    // Workspace admin operations span every namespace (retention, deletion
    // verification, credential management, usage metering): a credential bound
    // to a private memory namespace never holds `admin`, even through an
    // extension role.
    if permission == "admin" && p.memory_scope().is_private() {
        return Ok(false);
    }
    if permission == "approve" && p.self_review() && role_grants(db, p, "propose")? {
        return Ok(true);
    }
    if p.permits(permission) {
        return Ok(true);
    }
    if p.role == "owner" || CREDENTIAL_ROLES.contains(&p.role.as_str()) {
        return Ok(false);
    }
    Ok(
        crate::extension::installed().role_permits(db, &p.workspace, &p.role, permission)?
            == Some(true),
    )
}
/// Every installed extension allows `p` the permission
/// (`Extension::authorize`); the owner capability is never asked about.
fn extensions_allow(db: &Connection, p: &Principal, permission: &str) -> Result<()> {
    if p.role == "owner" {
        return Ok(());
    }
    crate::extension::installed().authorize(
        db,
        p,
        &mut crate::extension::AccessRequest::new(crate::extension::Access::Permission(permission)),
    )
}
/// Whether `p` holds `permission` as [`authorize_hash`] decides it, for checks
/// inside an authorized transaction that need a further permission.
pub fn permitted(db: &Connection, p: &Principal, permission: &str) -> Result<bool> {
    Ok(role_grants(db, p, permission)? && extensions_allow(db, p, permission).is_ok())
}
/// The `build.info` capabilities a program needs to honour `credential`,
/// sorted. A store may hold a table or view `credential_requirements`
/// (`credential_id`, `capability`), which an installed extension keeps for
/// the credentials it restricts in ways the core cannot enforce, each with a
/// capability that extension sets. A program without the capability refuses
/// the credential ([`authorize_hash`]) instead of granting its role in full,
/// so the restriction holds, failing closed, wherever the store or a
/// portable backup of it is opened; a program with it leaves the credential
/// to its extensions' hooks. Empty when the store declares none.
pub fn required_capabilities(db: &Connection, credential: &str) -> Result<Vec<String>> {
    let declared = table_exists(db, "credential_requirements")?;
    if !declared {
        return Ok(Vec::new());
    }
    Ok(rows(
        db,
        "SELECT DISTINCT capability FROM credential_requirements WHERE credential_id=? ORDER BY capability",
        [credential],
    )?
    .iter()
    .map(|row| s(row, "capability").to_string())
    .collect())
}
/// Whether this program has every capability `credential` requires
/// ([`required_capabilities`]).
fn requirements_met(db: &Connection, credential: &str) -> Result<bool> {
    let required = required_capabilities(db, credential)?;
    if required.is_empty() {
        return Ok(true);
    }
    let capabilities = crate::core_capabilities::capabilities();
    Ok(required
        .iter()
        .all(|capability| capabilities[capability.as_str()] == true))
}
pub fn repo(db: &Connection, p: &Principal, identifier: &str) -> Result<Value> {
    let mut row = one(
        db,
        "SELECT * FROM repo_projects WHERE id=? AND workspace_id=?",
        params![identifier, p.workspace],
    )?
    .ok_or_else(|| Error::bad("Repository not found in this workspace"))?;
    if !crate::graph_projection::repo_readable(db, p, identifier)? {
        return Err(Error::denied());
    }
    decode(&mut row, "metadata")?;
    Ok(row)
}
pub fn heads(db: &Connection, repository: &str) -> Result<BTreeMap<String, String>> {
    Ok(rows(
        db,
        "SELECT path,sha256 FROM repo_heads WHERE repository_id=?",
        [repository],
    )?
    .iter()
    .map(|v| (s(v, "path").into(), s(v, "sha256").into()))
    .collect())
}
pub fn event(db: &Connection, repository: &str, kind: &str, value: Value) -> Result<()> {
    event_in(db, repository, None, kind, value)
}
/// An event about memory of `scope` (its ids are that namespace's): stamped
/// with the namespace, so a namespace's export and delete take it along.
pub fn event_scoped(
    db: &Connection,
    repository: &str,
    scope: &scope::MemoryScope,
    kind: &str,
    value: Value,
) -> Result<()> {
    event_in(db, repository, scope.bind(), kind, value)
}
/// An event of a job, stamped with the namespace the job was queued in.
pub fn job_event(
    db: &Connection,
    repository: &str,
    job: &str,
    kind: &str,
    value: Value,
) -> Result<()> {
    db.execute(
        "INSERT INTO repo_events(repository_id,kind,data,created_at,memory_namespace) VALUES(?,?,?,?,(SELECT memory_namespace FROM am_jobs WHERE id=?))",
        params![repository, kind, value.to_string(), now(), job],
    )?;
    Ok(())
}
/// Only for this module and [`crate::memory`]'s private save path, which
/// already hold a namespace that came from a [`scope::MemoryScope`].
pub(crate) fn event_in(
    db: &Connection,
    repository: &str,
    namespace: Option<&str>,
    kind: &str,
    value: Value,
) -> Result<()> {
    db.execute(
        "INSERT INTO repo_events(repository_id,kind,data,created_at,memory_namespace) VALUES(?,?,?,?,?)",
        params![repository, kind, value.to_string(), now(),namespace],
    )?;
    Ok(())
}
pub fn invalidate(db: &Connection, repository: &str) -> Result<()> {
    crate::projection::enqueue(db, repository, "source_or_permission_state_changed")?;
    graphicle_memory::cache::clear(repository).map_err(Error::bad)?;
    db.execute(
        "DELETE FROM am_query_cache WHERE repository_id=?",
        [repository],
    )?;
    Ok(())
}

/// The statement that locks a namespace row for a write in the namespace,
/// or `None` where the engine needs no row lock (SQLite serializes writers
/// through `BEGIN IMMEDIATE`). `FOR KEY SHARE` does not conflict with itself
/// or with the `UPDATE` of a timestamp column, so calls and jobs of one
/// namespace run side by side; it conflicts with the `FOR UPDATE` of
/// [`lock_namespace_for_erase`].
pub(crate) fn namespace_write_lock(engine: crate::db::Engine) -> Option<&'static str> {
    (engine == crate::db::Engine::Postgres).then_some(
        "SELECT 1 FROM am_memory_namespaces WHERE workspace_id=? AND name=? FOR KEY SHARE",
    )
}

/// The statement that locks a namespace row for an intra-namespace serialized
/// write (`work_state.write`) on PostgreSQL: `FOR NO KEY UPDATE` serializes
/// writers in the same namespace against each other and against `FOR UPDATE`
/// (`erase` / `revoke`), without blocking unrelated namespaces or shared-scope
/// transactions.
pub(crate) fn namespace_serialized_write_lock(engine: crate::db::Engine) -> Option<&'static str> {
    (engine == crate::db::Engine::Postgres).then_some(
        "SELECT 1 FROM am_memory_namespaces WHERE workspace_id=? AND name=? FOR NO KEY UPDATE",
    )
}

/// The statement that locks a namespace row for an erase or a restore.
const NAMESPACE_ERASE_LOCK: &str =
    "SELECT 1 FROM am_memory_namespaces WHERE workspace_id=? AND name=? FOR UPDATE";

/// The statement that locks a namespace row for an erase or a restore, or
/// `None` where the engine needs no row lock (SQLite).
pub(crate) fn namespace_erase_lock(engine: crate::db::Engine) -> Option<&'static str> {
    (engine == crate::db::Engine::Postgres).then_some(NAMESPACE_ERASE_LOCK)
}

/// Acquire a shared row lock (`FOR KEY SHARE`) on the namespace's row of
/// `am_memory_namespaces` on PostgreSQL. Writes in one namespace share it and
/// do not wait for each other; [`lock_namespace_for_erase`] (`FOR UPDATE`)
/// waits for every holder to commit and blocks new holders until it commits.
/// SQLite already serializes writers through `BEGIN IMMEDIATE`.
pub(crate) fn lock_namespace_for_write(
    db: &Connection,
    workspace: &str,
    namespace: &str,
) -> Result<()> {
    if let Some(sql) = namespace_write_lock(db.engine()) {
        let _ = db
            .query_row(sql, params![workspace, namespace], |r| r.get::<_, i64>(0))
            .optional()?;
    }
    Ok(())
}

/// Acquire `FOR NO KEY UPDATE` on `am_memory_namespaces` on PostgreSQL to
/// serialize writers within the same namespace against each other and against
/// `FOR UPDATE` (`erase` / `revoke`).
pub(crate) fn lock_namespace_for_serialized_write(
    db: &Connection,
    workspace: &str,
    namespace: &str,
) -> Result<()> {
    if let Some(sql) = namespace_serialized_write_lock(db.engine()) {
        let _ = db
            .query_row(sql, params![workspace, namespace], |r| r.get::<_, i64>(0))
            .optional()?;
    }
    Ok(())
}

/// Acquire an exclusive row lock (`FOR UPDATE`) on `am_memory_namespaces` on
/// PostgreSQL for destructive or whole-namespace operations (`erase`,
/// `restore`), waiting for in-flight writes in `namespace` (which hold
/// `FOR KEY SHARE`) to finish and blocking new ones until this transaction
/// commits.
pub(crate) fn lock_namespace_for_erase(
    db: &Connection,
    workspace: &str,
    namespace: &str,
) -> Result<()> {
    if let Some(sql) = namespace_erase_lock(db.engine()) {
        let _ = db
            .query_row(sql, params![workspace, namespace], |r| r.get::<_, i64>(0))
            .optional()?;
    }
    Ok(())
}

/// [`invalidate`] for a memory change in one scope: leaves other namespaces'
/// cached query vectors untouched so saving memory in one namespace never
/// evicts or reveals activity to another.
pub(crate) fn invalidate_scope(
    db: &Connection,
    repository: &str,
    namespace: Option<&str>,
) -> Result<()> {
    crate::projection::enqueue(db, repository, "source_or_permission_state_changed")?;
    graphicle_memory::cache::clear(repository).map_err(Error::bad)?;
    db.execute(
        "DELETE FROM am_query_cache WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ?",
        params![repository, namespace],
    )?;
    Ok(())
}

#[cfg(test)]
mod namespace_lock_tests {
    use super::{namespace_erase_lock, namespace_serialized_write_lock, namespace_write_lock};
    use crate::db::Engine;

    /// On PostgreSQL a namespace write takes `FOR KEY SHARE`, which does not
    /// conflict with itself, so requests and jobs of one namespace do not
    /// serialize; an intra-namespace serialized write takes `FOR NO KEY UPDATE`;
    /// an erase takes `FOR UPDATE`, which conflicts with both. SQLite takes no
    /// row lock.
    #[test]
    fn namespace_writes_share_the_row_lock_and_erase_excludes_them() {
        let write = namespace_write_lock(Engine::Postgres).unwrap();
        assert!(write.ends_with(" FOR KEY SHARE"), "{write}");
        assert!(!write.contains("NO KEY UPDATE"), "{write}");
        let serialized = namespace_serialized_write_lock(Engine::Postgres).unwrap();
        assert!(serialized.ends_with(" FOR NO KEY UPDATE"), "{serialized}");
        let erase = namespace_erase_lock(Engine::Postgres).unwrap();
        assert!(erase.ends_with(" FOR UPDATE"), "{erase}");
        assert!(!erase.contains("NO KEY"), "{erase}");
        assert_eq!(namespace_write_lock(Engine::Sqlite), None);
        assert_eq!(namespace_serialized_write_lock(Engine::Sqlite), None);
        assert_eq!(namespace_erase_lock(Engine::Sqlite), None);
    }
}

#[cfg(test)]
mod analysis_row_tests {
    use super::analysis_row;
    use serde_json::{Value, json};

    const REVISIONS: [&str; 2] = ["complete-revision", "limited-revision"];

    #[test]
    fn a_complete_analysis_keeps_the_structure_revision() {
        let limits = crate::limits::Limits::default().analysis_request();
        let (revision, data) =
            analysis_row("main.py", "def main():\n    work()\n", &limits, REVISIONS).unwrap();
        let analysis: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(revision, REVISIONS[0]);
        assert_eq!(analysis["complete"], true, "{analysis}");
        assert!(analysis.get("limited").is_none());
    }

    #[test]
    fn a_limited_analysis_is_kept_under_the_limited_revision() {
        let (revision, data) = analysis_row(
            "main.py",
            "def main():\n    one()\n    two()\n",
            &json!({"calls":1}),
            REVISIONS,
        )
        .unwrap();
        let analysis: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(revision, REVISIONS[1]);
        assert_eq!(analysis["limited"], "calls");
        assert_eq!(analysis["calls"].as_array().unwrap().len(), 1);
    }

    /// Any other failure of a file's analysis records the file as skipped,
    /// with the reason, instead of failing the sync (here the analysis
    /// refuses its request).
    #[test]
    fn a_failed_analysis_is_recorded_as_skipped_with_its_reason() {
        let (revision, data) = analysis_row(
            "main.py",
            "def main():\n    work()\n",
            &json!({"calls":0}),
            REVISIONS,
        )
        .unwrap();
        let analysis: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(revision, REVISIONS[1]);
        assert_eq!(
            analysis["skipped"],
            "Analysis limit calls must be a positive integer"
        );
        assert_eq!(analysis["complete"], false);
        assert_eq!(analysis["symbols"], json!([]));
        assert_eq!(
            analysis["issues"][0],
            "Not analysed: Analysis limit calls must be a positive integer; searchable as text only"
        );
    }

    /// A failure that is not about the file is not cached as the file's.
    #[test]
    fn installation_failures_fail_and_transient_ones_are_retried() {
        assert!(super::parser_unavailable(
            "Bundled parser unavailable: rust"
        ));
        assert!(super::parser_unavailable("Parser grammar is incompatible"));
        assert!(!super::parser_unavailable("Source contains syntax errors"));
        assert!(super::transient_failure("Source parsing did not complete"));
        assert!(super::transient_failure(
            "Native operation failed; no result accepted"
        ));
        assert!(super::transient_failure(
            "Source analysis failed: parse timeout exceeded"
        ));
        assert!(!super::transient_failure(
            "Analysis limit calls must be a positive integer"
        ));
    }
}

#[cfg(test)]
mod lock_site_tests {
    use super::crate_relative;

    #[test]
    fn lock_report_sites_are_relative_to_their_crate() {
        // Paths as rustc gives them on this system: from `/`, or `C:\`.
        let separator = std::path::MAIN_SEPARATOR_STR;
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let absolute = |parts: &[&str]| format!("{root}{}", parts.join(separator));
        let relative = |parts: &[&str]| parts.join(separator);
        let manifest = format!("{}/src/jobs.rs", env!("CARGO_MANIFEST_DIR"));
        assert_eq!(crate_relative(&manifest), "src/jobs.rs");
        assert_eq!(crate_relative("src/jobs.rs"), "src/jobs.rs");
        assert_eq!(
            crate_relative(&absolute(&[
                "builds", "pro", "src", "service", "team", "oidc.rs"
            ])),
            relative(&["src", "service", "team", "oidc.rs"])
        );
        let registry = [
            "home",
            "ci",
            ".cargo",
            "registry",
            "src",
            "index.example-1",
            "dep-1.0",
            "src",
            "lib.rs",
        ];
        assert_eq!(
            crate_relative(&absolute(&registry)),
            relative(&["src", "lib.rs"])
        );
    }
}

#[cfg(test)]
mod client_path_tests {
    use super::client_path;

    #[test]
    fn client_paths_keep_the_relative_path_rules() {
        assert_eq!(client_path("src/app.py").unwrap(), "src/app.py");
        assert!(client_path("../x").is_err() && client_path("/etc/passwd").is_err());
        #[cfg(windows)]
        {
            assert_eq!(client_path(r"src\app.py").unwrap(), "src/app.py");
            for refused in [r"..\x", r"C:\x", "C:x", r"\\server\share\x", r"\x", r"a\\b"] {
                assert!(client_path(refused).is_err(), "{refused}");
            }
        }
        #[cfg(not(windows))]
        {
            assert!(client_path(r"src\app.py").is_err());
            assert_eq!(client_path("C:x").unwrap(), "C:x");
        }
    }
}

#[cfg(test)]
mod reader_format_tests {
    use super::{READER_FORMAT, Store, require_reader};

    /// Read-only mode names a folder with no store as missing, not as one
    /// last used by an unknown version, and creates nothing there.
    #[test]
    fn read_only_mode_names_a_missing_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("typo");
        let Some(error) = Store::open_read_only(&missing).err() else {
            panic!("a missing folder opened read-only");
        };
        assert!(
            error
                .message
                .starts_with("There is no Graphicle data folder at "),
            "{}",
            error.message
        );
        assert!(!missing.exists());
    }

    /// A store that requires a newer store format is refused at open,
    /// before anything in it changes; one this program reads opens.
    #[test]
    fn a_store_that_needs_a_newer_program_is_refused_at_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let db = store.connect().unwrap();
        require_reader(&db, "restrictions", READER_FORMAT, "0.1.3").unwrap();
        drop(db);
        assert!(Store::open(dir.path()).is_ok());
        let db = store.connect().unwrap();
        require_reader(&db, "later", READER_FORMAT + 1, "9.9.9").unwrap();
        // Whether the row was rewritten: SQLite's `total_changes()`, or on
        // PostgreSQL the row's version (`xmin`, the transaction that last
        // wrote it).
        let written = |db: &crate::db::Connection| -> String {
            let sql = if db.engine() == crate::db::Engine::Sqlite {
                "SELECT CAST(total_changes() AS TEXT)"
            } else {
                "SELECT xmin::text FROM store_readers WHERE reason='later'"
            };
            db.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let changed = written(&db);
        // Unchanged records are not rewritten.
        require_reader(&db, "later", READER_FORMAT + 1, "9.9.9").unwrap();
        let again = written(&db);
        assert_eq!(changed, again);
        drop(db);
        let error = Store::open(dir.path()).err().expect("refused");
        assert!(
            error.message.starts_with(&format!(
                "This store needs Graphicle 9.9.9 or newer (store format {})",
                READER_FORMAT + 1
            )),
            "{}",
            error.message
        );
        store
            .connect()
            .unwrap()
            .execute("DELETE FROM store_readers WHERE reason='later'", [])
            .unwrap();
        assert!(Store::open(dir.path()).is_ok());
    }
}

#[cfg(test)]
mod credential_requirement_tests {
    use super::{Store, required_capabilities, s};
    use serde_json::json;

    /// A credential the store requires a capability for is refused by a
    /// program without it (this Core build), also for a permission its role
    /// grants; one this program has leaves it usable, as are credentials the
    /// store names no requirement for and the owner capability.
    #[test]
    fn a_credential_needs_the_capabilities_the_store_requires_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let created = store.create_workspace("Requirements").unwrap();
        let (workspace, owner) = (s(&created, "id"), s(&created, "capability"));
        let grant = |label: &str| {
            let granted = store
                .grant(workspace, owner, &json!({"label":label,"role":"agent"}))
                .unwrap();
            (
                s(&granted, "id").to_string(),
                s(&granted, "capability").to_string(),
            )
        };
        let (restricted, restricted_token) = grant("restricted");
        let (_, plain_token) = grant("plain");
        let usable = |token: &str, permission: &str| {
            store
                .authorized(workspace, token, permission, |_, _| Ok(()))
                .is_ok()
        };
        let db = store.connect().unwrap();
        assert!(required_capabilities(&db, &restricted).unwrap().is_empty());
        db.execute_batch(
            "CREATE TABLE credential_requirements(credential_id TEXT, capability TEXT)",
        )
        .unwrap();
        // A capability every build has.
        db.execute(
            "INSERT INTO credential_requirements VALUES(?,'memory')",
            [&restricted],
        )
        .unwrap();
        assert!(usable(&restricted_token, "propose"));
        // One no installed extension sets.
        db.execute(
            "INSERT INTO credential_requirements VALUES(?,'unknown_restriction')",
            [&restricted],
        )
        .unwrap();
        assert_eq!(
            required_capabilities(&db, &restricted).unwrap(),
            ["memory", "unknown_restriction"]
        );
        assert!(!usable(&restricted_token, "read"));
        assert!(!usable(&restricted_token, "propose"));
        assert!(usable(&plain_token, "propose"));
        assert!(usable(owner, "admin"));
        db.execute("DELETE FROM credential_requirements", [])
            .unwrap();
        assert!(usable(&restricted_token, "propose"));
    }
}
