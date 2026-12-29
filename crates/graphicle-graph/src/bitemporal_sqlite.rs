// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/bitemporal.py
//! The history of a graph as an indexed SQLite database, for a history too
//! large to load whole: a question reads the rows it needs. The database is
//! derived; history.json stays the source.
use crate::{
    Error, Result,
    bitemporal::{
        History, Lookup, Neighborhood, SEPARATOR, Slice, View, choose_commit, node_link, other_end,
        text,
    },
};
use rusqlite::{Connection, OpenFlags, params, params_from_iter, types::Value as Sql};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
};

const TABLES: &str = "
CREATE TABLE commits (
    seq INTEGER PRIMARY KEY, sha TEXT, short TEXT,
    valid_time TEXT, tx_time TEXT
);
CREATE TABLE versions (
    kind TEXT, entity TEXT,
    src TEXT, tgt TEXT,
    valid_from TEXT, valid_to TEXT,
    tx_from TEXT, tx_to TEXT,
    commit_from INTEGER, commit_to INTEGER,
    attrs TEXT
);
CREATE INDEX ix_commit ON versions (kind, commit_from, commit_to);
CREATE INDEX ix_valid ON versions (kind, valid_from, valid_to, tx_from, tx_to);
-- neighbourhood lookups: find the edges incident to a node without scanning the
-- whole version log (the subset-query case where sqlite beats loading the blob).
CREATE INDEX ix_src ON versions (src);
CREATE INDEX ix_tgt ON versions (tgt);
";

/// What [`export_sqlite`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Exported {
    pub versions: usize,
    pub commits: usize,
}

fn failed(error: &rusqlite::Error) -> Error {
    Error::External(format!("history store: {error}"))
}

/// Writes `history` into a new store at `path`. A file or a link there is
/// replaced, once the store is complete.
pub fn export_sqlite(history: &History, path: &Path) -> Result<Exported> {
    let name = path.file_name().ok_or("the store needs a file name")?;
    let folder = path.parent().unwrap_or(Path::new(""));
    let folder = crate::fsutil::resolve_missing(folder)?;
    std::fs::create_dir_all(&folder)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".gfy-").suffix(".tmp");
    // As any new file: 0666 less the umask.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let store = builder.tempfile_in(&folder)?.into_temp_path();
    let mut db = Connection::open(&store).map_err(|error| failed(&error))?;
    let written = fill(&mut db, history).map_err(|error| failed(&error))?;
    // Windows does not rename an open file.
    db.close().map_err(|(_, error)| failed(&error))?;
    crate::paths::os_replace_with_fallback(&store, &folder.join(name))?;
    Ok(written)
}

fn fill(db: &mut Connection, history: &History) -> rusqlite::Result<Exported> {
    // An export that stops half way leaves nothing to roll back to.
    db.execute_batch("PRAGMA journal_mode = OFF")?;
    let all = db.transaction()?;
    all.execute_batch(TABLES)?;
    let mut written = Exported {
        versions: 0,
        commits: 0,
    };
    {
        let mut insert = all.prepare("INSERT INTO commits VALUES (?,?,?,?,?)")?;
        for commit in history.commits() {
            insert.execute(params![
                commit.get("seq").and_then(Value::as_i64),
                text(commit, "sha"),
                text(commit, "short"),
                text(commit, "valid_time"),
                text(commit, "tx_time"),
            ])?;
            written.commits += 1;
        }
        let mut insert = all.prepare("INSERT INTO versions VALUES (?,?,?,?,?,?,?,?,?,?,?)")?;
        for (kind, bucket) in [("node", "nodes"), ("edge", "edges")] {
            for (entity, versions) in history.versions(bucket) {
                let mut ends = entity.split(SEPARATOR).filter(|_| kind == "edge");
                let (src, tgt) = (ends.next(), ends.next());
                for version in versions {
                    let mut attrs = vec![];
                    crate::python_json::write_compact(&mut attrs, &version["attrs"], true)
                        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
                    let ordinal = |key| version.get(key).and_then(Value::as_i64);
                    insert.execute(params![
                        kind,
                        entity,
                        src,
                        tgt,
                        text(version, "valid_from"),
                        text(version, "valid_to"),
                        text(version, "tx_from"),
                        text(version, "tx_to"),
                        ordinal("commit_from"),
                        ordinal("commit_to"),
                        String::from_utf8_lossy(&attrs),
                    ])?;
                    written.versions += 1;
                }
            }
        }
    }
    all.commit()?;
    Ok(written)
}

/// Which rows a state shows, the values its condition takes, and what the
/// last recorded of an entity's rows is told by.
fn visible(slice: &Slice) -> (&'static str, Vec<Sql>, &'static str) {
    match slice {
        Slice::Commit(seq) => (
            "commit_from IS NOT NULL AND commit_from <= ? \
             AND (commit_to IS NULL OR ? < commit_to)",
            vec![Sql::Integer(*seq); 2],
            "commit_from",
        ),
        Slice::Instant { valid, tx } => (
            "(valid_from IS NULL OR valid_from <= ?) \
             AND (valid_to IS NULL OR ? < valid_to) \
             AND (tx_from IS NULL OR tx_from <= ?) \
             AND (tx_to IS NULL OR ? < tx_to)",
            [valid, valid, tx, tx]
                .map(|time| Sql::Text(time.clone()))
                .into(),
            "COALESCE(tx_from, '')",
        ),
        Slice::Live => ("valid_to IS NULL AND tx_to IS NULL", vec![], "NULL"),
    }
}

/// A history store, opened to be read.
pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        crate::stored_paths::check_graph_file(path)?;
        if !path.is_file() {
            return Err(format!("history store not found: {}", path.display()).into());
        }
        // Without the URI form, so that a name such as `file:x?mode=rwc`
        // stays a name.
        let how = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, how).map_err(|error| failed(&error))?;
        // The store can come from anyone: its schema calls no function that
        // acts outside the database.
        db.execute_batch("PRAGMA trusted_schema = OFF")
            .map_err(|error| failed(&error))?;
        Ok(Self { db })
    }

    fn commit_seq(&self, sha: &str) -> std::result::Result<i64, Lookup> {
        let find = || -> rusqlite::Result<Vec<(i64, String)>> {
            self.db
                .prepare(
                    "SELECT seq, sha FROM commits WHERE sha = ?1 \
                     OR (length(?1) >= 4 AND lower(substr(sha, 1, length(?1))) = lower(?1))",
                )?
                .query_map([sha], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        };
        choose_commit(sha, &find().map_err(|error| failed(&error))?)
    }

    /// The entities of `kind` that `slice` shows and `only` (a condition and
    /// its values) lets in, in the order of their keys.
    fn shown(
        &self,
        kind: &str,
        slice: &Slice,
        (only, given): (&str, Vec<Sql>),
    ) -> Result<Vec<(String, Value)>> {
        let (fits, values, recorded) = visible(slice);
        let find = || -> rusqlite::Result<Vec<(String, String)>> {
            let mut query = self.db.prepare(&format!(
                "SELECT entity, attrs FROM versions WHERE kind = ? AND {only} AND {fits} \
                 ORDER BY entity, {recorded}, rowid DESC"
            ))?;
            let kind = Sql::Text(kind.to_owned());
            let values = std::iter::once(kind).chain(given).chain(values);
            let mut rows = query.query(params_from_iter(values))?;
            let mut found: Vec<(String, String)> = vec![];
            while let Some(row) = rows.next()? {
                let (entity, attrs): (String, String) = (row.get(0)?, row.get(1)?);
                match found.last_mut() {
                    Some(last) if last.0 == entity => last.1 = attrs,
                    _ => found.push((entity, attrs)),
                }
            }
            Ok(found)
        };
        find()
            .map_err(|error| failed(&error))?
            .into_iter()
            .map(|(entity, attrs)| match serde_json::from_str(&attrs) {
                Ok(attrs @ Value::Object(_)) => Ok((entity, attrs)),
                _ => Err(Error::External(
                    "history store: a version holds no record".to_owned(),
                )),
            })
            .collect()
    }

    fn materialize(&self, slice: &Slice) -> Result<Value> {
        let all = |kind| -> Result<Vec<Value>> {
            let found = self.shown(kind, slice, ("TRUE", vec![]))?;
            Ok(found.into_iter().map(|(_, attrs)| attrs).collect())
        };
        Ok(node_link(all("node")?, all("edge")?))
    }

    /// [`History::as_of`], in the order of the keys.
    pub fn as_of(&self, valid_at: Option<&str>, tx_at: Option<&str>) -> Result<Value> {
        self.materialize(&Slice::instant(valid_at, tx_at))
    }

    /// [`History::at_commit`], in the order of the keys.
    pub fn at_commit(&self, sha: &str) -> std::result::Result<Value, Lookup> {
        Ok(self.materialize(&Slice::Commit(self.commit_seq(sha)?))?)
    }

    /// [`History::neighbors`], read from the edges that touch the node only.
    pub fn neighbors(&self, id: &str, view: &View) -> std::result::Result<Neighborhood, Lookup> {
        /// Fewer than the values one query can take.
        const AT_ONCE: usize = 10_000;
        let slice = Slice::of(view, |sha| self.commit_seq(sha))?;
        let ends = vec![Sql::Text(id.to_owned()); 2];
        let edges = self.shown("edge", &slice, ("(src = ? OR tgt = ?)", ends))?;
        let others: BTreeSet<&str> = edges
            .iter()
            .filter_map(|(key, _)| other_end(key, id))
            .collect();
        let mut asked = others.clone();
        asked.insert(id);
        let asked: Vec<Sql> = asked
            .into_iter()
            .map(|id| Sql::Text(id.to_owned()))
            .collect();
        let mut nodes = HashMap::new();
        for ids in asked.chunks(AT_ONCE) {
            let only = format!("entity IN ({})", vec!["?"; ids.len()].join(","));
            nodes.extend(self.shown("node", &slice, (&only, ids.to_vec()))?);
        }
        Ok(Neighborhood {
            node: nodes.get(id).cloned(),
            neighbors: others
                .iter()
                .filter_map(|other| nodes.get(*other).cloned())
                .collect(),
            edges: edges.into_iter().map(|(_, attrs)| attrs).collect(),
        })
    }
}
