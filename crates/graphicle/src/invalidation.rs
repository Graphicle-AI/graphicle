//! Dependency index and staleness markers for derived artifacts.
//!
//! Producers of derived data (chunks, embeddings, graph nodes, summaries, cached
//! answers) record what they were derived from with [`record_dependency`].  When a
//! source changes, [`invalidate_source`] walks the dependency graph transitively and
//! marks every dependent stale in `gf_stale`.  Readers report the workspace-wide
//! [`Freshness`] so callers can see when an answer may rest on outdated artifacts.
use crate::db::{Connection, OptionalExtension, params};
use crate::{Result, now};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Artifact kinds used as `kind` in `gf_dependencies` and `gf_stale`.
pub const FILE: &str = "file";
pub const CHUNK: &str = "chunk";
pub const EMBEDDING: &str = "embedding";
pub const GRAPH_NODE: &str = "graph_node";
pub const GRAPH_EDGE: &str = "graph_edge";
pub const COMMUNITY: &str = "community";
pub const SUMMARY: &str = "summary";
pub const REPORT: &str = "report";
pub const DOCUMENT: &str = "document";
pub const MEMORY: &str = "memory";
pub const ANSWER: &str = "answer";
pub const PRINCIPAL: &str = "principal";
pub const SOURCE: &str = "source";
/// One anchored document chunk of the semantic overlay (`gf_anchor_edges`).
pub const ANCHOR: &str = "anchor";
/// A source whose last dependency walk stopped at [`WALK_LIMIT`]: some of its
/// dependents may be outdated without a marker of their own. The marker's id
/// is [`incomplete_id`] of the source; [`freshness`] counts it, and so does
/// [`repository_freshness`] of every repository, as an outdated answer or
/// memory is. The next walk from the same source that finishes clears it.
pub const INCOMPLETE: &str = "invalidation_incomplete";

/// The id of an [`INCOMPLETE`] marker: a file's own id (which carries its
/// repository, so a project's purge removes it), else `<kind>:<id>`, so that
/// walks from different kinds of source with the same id (a connector
/// document and its permission source) keep separate markers.
pub fn incomplete_id(kind: &str, id: &str) -> String {
    if kind == FILE {
        id.to_string()
    } else {
        format!("{kind}:{id}")
    }
}

/// Upper bound on the number of artifacts marked in one transitive walk.
const WALK_LIMIT: usize = 100_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Freshness {
    pub stale_count: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub oldest_since: Option<String>,
}

impl Freshness {
    pub fn is_fresh(&self) -> bool {
        self.stale_count == 0
    }
}

/// Build the composite identifier used for a repository-scoped file artifact.
pub fn file_id(repository: &str, path: &str) -> String {
    format!("{repository}:{path}")
}
/// Build the composite identifier used for a repository-scoped graph node.
pub fn node_id(repository: &str, node: &str) -> String {
    format!("{repository}:{node}")
}
/// Build the composite identifier of one anchored chunk ([`ANCHOR`]).
pub fn anchor_id(repository: &str, chunk: &str) -> String {
    format!("{repository}:{chunk}")
}
/// Build the composite identifier used for a repository-scoped chunk.
pub fn chunk_id(repository: &str, path: &str, line: i64) -> String {
    format!("{repository}:{path}:{line}")
}

/// Record that `dependent` was derived from `source`.  Idempotent.
pub fn record_dependency(
    db: &Connection,
    workspace: &str,
    dependent: (&str, &str),
    source: (&str, &str),
) -> Result<()> {
    if dependent == source {
        return Ok(());
    }
    db.execute(
        "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING",
        params![workspace, dependent.0, dependent.1, source.0, source.1, now()],
    )?;
    Ok(())
}

/// Remove every dependency edge recorded for `dependent` (before re-recording).
pub fn forget_dependent(db: &Connection, workspace: &str, dependent: (&str, &str)) -> Result<()> {
    db.execute(
        "DELETE FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id=?",
        params![workspace, dependent.0, dependent.1],
    )?;
    Ok(())
}

/// Mark a single artifact stale without walking dependents.
pub fn mark_stale(
    db: &Connection,
    workspace: &str,
    kind: &str,
    id: &str,
    reason: &str,
) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO gf_stale(workspace,kind,id,reason,since) VALUES(?,?,?,?,?) ON CONFLICT(workspace,kind,id) DO UPDATE SET reason=excluded.reason",
    )?
    .execute(params![workspace, kind, id, reason, now()])?;
    Ok(())
}

/// Mark every artifact that (transitively) depends on `source` as stale.
///
/// The source itself is not marked; returns the `(kind, id)` pairs marked, in
/// breadth-first order, without duplicates.
pub fn invalidate_source(
    db: &Connection,
    workspace: &str,
    source: (&str, &str),
    reason: &str,
) -> Result<Vec<(String, String)>> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    seen.insert((source.0.to_string(), source.1.to_string()));
    let mut frontier: Vec<(String, String)> = vec![(source.0.to_string(), source.1.to_string())];
    let mut marked: Vec<(String, String)> = Vec::new();
    let mut overflow = false;

    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let query = if sqlite {
        "SELECT dependent_kind,dependent_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND source_id IN (SELECT value FROM json_each(?))"
    } else {
        "SELECT dependent_kind,dependent_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND source_id = ANY(CAST(?::text AS text[]))"
    };
    {
        let mut statement = db.prepare_cached(query)?;
        while !frontier.is_empty() && !overflow {
            let mut by_kind: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (kind, id) in frontier {
                by_kind.entry(kind).or_default().push(id);
            }
            let mut next_frontier: Vec<(String, String)> = Vec::new();
            'walk: for (kind, ids) in &by_kind {
                for chunk in ids.chunks(crate::db::Batch::ROWS) {
                    let arg = if sqlite {
                        serde_json::json!(chunk).to_string()
                    } else {
                        crate::db::text_array(chunk)
                    };
                    let mut rows = statement.query(params![workspace, kind, arg])?;
                    while let Some(row) = rows.next()? {
                        let dep = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
                        if !seen.insert(dep.clone()) {
                            continue;
                        }
                        if marked.len() >= WALK_LIMIT {
                            overflow = true;
                            break 'walk;
                        }
                        marked.push(dep.clone());
                        next_frontier.push(dep);
                    }
                }
            }
            frontier = next_frontier;
        }
    }

    if !marked.is_empty() {
        let stamp = now();
        let mut batch = db.batch(
            "INSERT INTO gf_stale(workspace,kind,id,reason,since) VALUES",
            5,
            " ON CONFLICT(workspace,kind,id) DO UPDATE SET reason=excluded.reason",
        );
        for (kind, id) in &marked {
            batch.push(params![workspace, kind, id, reason, stamp])?;
        }
        batch.flush()?;
    }
    if overflow {
        // The change itself goes on (a sync commit, a deleted document):
        // failing it would stop every later sync of the project. The walk
        // stops here, and the source says so.
        mark_stale(
            db,
            workspace,
            INCOMPLETE,
            &incomplete_id(source.0, source.1),
            &format!(
                "{reason}: the dependency walk from {} stopped at the {WALK_LIMIT}-artifact limit",
                source.0
            ),
        )?;
    } else {
        clear_stale(
            db,
            workspace,
            INCOMPLETE,
            &incomplete_id(source.0, source.1),
        )?;
    }
    Ok(marked)
}

pub fn is_stale(db: &Connection, workspace: &str, kind: &str, id: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM gf_stale WHERE workspace=? AND kind=? AND id=?",
            params![workspace, kind, id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Clear the stale marker for an artifact once it has been recomputed.
pub fn clear_stale(db: &Connection, workspace: &str, kind: &str, id: &str) -> Result<bool> {
    Ok(db.execute(
        "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id=?",
        params![workspace, kind, id],
    )? > 0)
}

/// Clear stale markers for many artifacts of one `kind` in batched statements
/// (one round trip per [`crate::db::Batch::ROWS`] ids).
pub fn clear_stale_many<S: AsRef<str>>(
    db: &Connection,
    workspace: &str,
    kind: &str,
    ids: &[S],
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    if db.engine() == crate::db::Engine::Sqlite {
        let mut stmt = db.prepare_cached(
            "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id IN (SELECT value FROM json_each(?))",
        )?;
        for chunk in ids.chunks(crate::db::Batch::ROWS) {
            let list: Vec<&str> = chunk.iter().map(AsRef::as_ref).collect();
            removed += stmt.execute(params![
                workspace,
                kind,
                serde_json::json!(list).to_string()
            ])?;
        }
        return Ok(removed);
    }
    let mut stmt = db.prepare_cached(
        "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id = ANY(CAST(?::text AS text[]))",
    )?;
    for chunk in ids.chunks(crate::db::Batch::ROWS) {
        removed += stmt.execute(params![workspace, kind, crate::db::text_array(chunk)])?;
    }
    Ok(removed)
}

/// Remove every dependency edge recorded for many dependents of one `kind` in
/// batched statements.
pub fn forget_dependents_many<S: AsRef<str>>(
    db: &Connection,
    workspace: &str,
    dependent_kind: &str,
    dependent_ids: &[S],
) -> Result<usize> {
    if dependent_ids.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    if db.engine() == crate::db::Engine::Sqlite {
        let mut stmt = db.prepare_cached(
            "DELETE FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id IN (SELECT value FROM json_each(?))",
        )?;
        for chunk in dependent_ids.chunks(crate::db::Batch::ROWS) {
            let list: Vec<&str> = chunk.iter().map(AsRef::as_ref).collect();
            removed += stmt.execute(params![
                workspace,
                dependent_kind,
                serde_json::json!(list).to_string()
            ])?;
        }
        return Ok(removed);
    }
    let mut stmt = db.prepare_cached(
        "DELETE FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id = ANY(CAST(?::text AS text[]))",
    )?;
    for chunk in dependent_ids.chunks(crate::db::Batch::ROWS) {
        removed += stmt.execute(params![
            workspace,
            dependent_kind,
            crate::db::text_array(chunk)
        ])?;
    }
    Ok(removed)
}

/// The exclusive upper bound for a byte/UTF-8 prefix range `[prefix, upper)`.
fn next_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut code = last as u32;
        loop {
            code += 1;
            if code > 0x10FFFF {
                break;
            }
            if let Some(next) = char::from_u32(code) {
                let mut out: String = chars.into_iter().collect();
                out.push(next);
                return Some(out);
            }
        }
    }
    None
}

/// Clear every stale marker of one kind whose id starts with `prefix`
/// (e.g. every graph node of a repository after a fresh projection).
pub fn clear_stale_prefix(
    db: &Connection,
    workspace: &str,
    kind: &str,
    prefix: &str,
) -> Result<usize> {
    if let Some(upper) = next_prefix(prefix) {
        let sql = if db.engine() == crate::db::Engine::Postgres {
            "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id COLLATE \"C\" >= ? AND id COLLATE \"C\" < ?"
        } else {
            "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id >= ? AND id < ?"
        };
        return Ok(db.execute(sql, params![workspace, kind, prefix, upper])?);
    }
    let pattern = format!("{}%", prefix.replace('%', "\\%").replace('_', "\\_"));
    Ok(db.execute(
        "DELETE FROM gf_stale WHERE workspace=? AND kind=? AND id LIKE ? ESCAPE '\\'",
        params![workspace, kind, pattern],
    )?)
}

/// Workspace-wide staleness summary.
pub fn freshness(db: &Connection, workspace: &str) -> Result<Freshness> {
    let mut statement = db
        .prepare("SELECT kind,count(*),min(since) FROM gf_stale WHERE workspace=? GROUP BY kind")?;
    let mut freshness = Freshness::default();
    for row in statement.query_map([workspace], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (kind, count, since) = row?;
        let count = u64::try_from(count).unwrap_or(0);
        freshness.stale_count += count;
        freshness.by_kind.insert(kind, count);
        match &freshness.oldest_since {
            Some(oldest) if *oldest <= since => {}
            _ => freshness.oldest_since = Some(since),
        }
    }
    Ok(freshness)
}

/// Freshness restricted to artifacts belonging to one repository (ids prefixed
/// with `repository:`), plus shared workspace-level artifacts (answers,
/// memories). Callers acting for a request's principal must use
/// [`repository_freshness_scoped`] so a namespace never sees another
/// namespace's or shared memory's stale counts.
pub fn repository_freshness(
    db: &Connection,
    workspace: &str,
    repository: &str,
) -> Result<Freshness> {
    repository_freshness_in(db, workspace, repository, None)
}

/// [`repository_freshness`] scoped to `scope`'s memory namespace: shared
/// source and graph artifacts plus only the memories, memory embeddings,
/// cached answers and credentials of `scope`.
pub fn repository_freshness_scoped(
    db: &Connection,
    workspace: &str,
    repository: &str,
    scope: &crate::memory_scope::MemoryScope,
) -> Result<Freshness> {
    repository_freshness_in(db, workspace, repository, scope.bind())
}

fn collect_matching_ids_2(
    db: &Connection,
    sqlite_sql: &str,
    pg_sql: &str,
    p1: &str,
    p2: Option<&str>,
    items: &[&str],
) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    if items.is_empty() {
        return Ok(found);
    }
    let mut unique: Vec<&str> = items.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let mut stmt = db.prepare_cached(if sqlite { sqlite_sql } else { pg_sql })?;
    for chunk in unique.chunks(crate::db::Batch::ROWS) {
        let arg = if sqlite {
            serde_json::json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        let mut rows = stmt.query(params![p1, p2, arg])?;
        while let Some(row) = rows.next()? {
            found.insert(row.get::<_, String>(0)?);
        }
    }
    Ok(found)
}

fn collect_matching_ids_1(
    db: &Connection,
    sqlite_sql: &str,
    pg_sql: &str,
    p1: &str,
    items: &[&str],
) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    if items.is_empty() {
        return Ok(found);
    }
    let mut unique: Vec<&str> = items.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let mut stmt = db.prepare_cached(if sqlite { sqlite_sql } else { pg_sql })?;
    for chunk in unique.chunks(crate::db::Batch::ROWS) {
        let arg = if sqlite {
            serde_json::json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        let mut rows = stmt.query(params![p1, arg])?;
        while let Some(row) = rows.next()? {
            found.insert(row.get::<_, String>(0)?);
        }
    }
    Ok(found)
}

fn repository_freshness_in(
    db: &Connection,
    workspace: &str,
    repository: &str,
    namespace: Option<&str>,
) -> Result<Freshness> {
    let prefix = format!("{repository}:");
    let candidates: Vec<(String, String, String)> = if let Some(upper) = next_prefix(&prefix) {
        let sql = if db.engine() == crate::db::Engine::Postgres {
            "SELECT kind,id,since FROM gf_stale WHERE workspace=?1 AND ((id COLLATE \"C\" >= ?2 AND id COLLATE \"C\" < ?3) OR kind IN ('answer','memory','principal','invalidation_incomplete'))"
        } else {
            "SELECT kind,id,since FROM gf_stale WHERE workspace=?1 AND ((id >= ?2 AND id < ?3) OR kind IN ('answer','memory','principal','invalidation_incomplete'))"
        };
        let mut statement = db.prepare_cached(sql)?;
        let mapped = statement.query_map(params![workspace, prefix, upper], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        mapped.collect::<std::result::Result<_, _>>()?
    } else {
        let pattern = format!("{}%", prefix.replace('%', "\\%").replace('_', "\\_"));
        let mut statement = db.prepare_cached(
            "SELECT kind,id,since FROM gf_stale WHERE workspace=? AND (id LIKE ? ESCAPE '\\' OR kind IN ('answer','memory','principal','invalidation_incomplete'))",
        )?;
        let mapped = statement.query_map(params![workspace, pattern], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        mapped.collect::<std::result::Result<_, _>>()?
    };

    let repo_prefix = format!("{repository}:");
    let memory_prefix = format!("{repository}:memory:");
    let mut memory_ids: Vec<&str> = Vec::new();
    let mut answer_hashes: Vec<&str> = Vec::new();
    let mut answer_dep_ids: Vec<&str> = Vec::new();
    let mut principal_ids: Vec<&str> = Vec::new();
    for (kind, id, _) in &candidates {
        match kind.as_str() {
            MEMORY => memory_ids.push(id.as_str()),
            EMBEDDING => {
                if let Some(memory_id) = id.strip_prefix(&memory_prefix) {
                    memory_ids.push(memory_id);
                }
            }
            ANSWER => {
                if let Some(request_hash) = id.strip_prefix(&repo_prefix) {
                    answer_hashes.push(request_hash);
                    answer_dep_ids.push(id.as_str());
                } else if !id.contains(':') {
                    answer_dep_ids.push(id.as_str());
                }
            }
            PRINCIPAL => principal_ids.push(id.as_str()),
            _ => {}
        }
    }

    let visible_memories = collect_matching_ids_2(
        db,
        "SELECT id FROM repo_memories WHERE repository_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND id IN (SELECT value FROM json_each(?3))",
        "SELECT id FROM repo_memories WHERE repository_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND id = ANY(CAST(?3::text AS text[]))",
        repository,
        namespace,
        &memory_ids,
    )?;
    let visible_answer_hashes = collect_matching_ids_2(
        db,
        "SELECT request_hash FROM am_model_cache WHERE repository_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND request_hash IN (SELECT value FROM json_each(?3))",
        "SELECT request_hash FROM am_model_cache WHERE repository_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND request_hash = ANY(CAST(?3::text AS text[]))",
        repository,
        namespace,
        &answer_hashes,
    )?;
    let remaining_answer_deps: Vec<&str> = answer_dep_ids
        .into_iter()
        .filter(|id| {
            !id.strip_prefix(&repo_prefix)
                .is_some_and(|h| visible_answer_hashes.contains(h))
        })
        .collect();
    let mut visible_answer_deps = collect_matching_ids_2(
        db,
        "SELECT d.dependent_id FROM gf_dependencies d JOIN credentials cr ON cr.capability_hash=d.source_id AND cr.workspace_id=d.workspace WHERE d.workspace=?1 AND d.dependent_kind='answer' AND d.source_kind='principal' AND cr.memory_namespace IS NOT DISTINCT FROM ?2 AND d.dependent_id IN (SELECT value FROM json_each(?3))",
        "SELECT d.dependent_id FROM gf_dependencies d JOIN credentials cr ON cr.capability_hash=d.source_id AND cr.workspace_id=d.workspace WHERE d.workspace=?1 AND d.dependent_kind='answer' AND d.source_kind='principal' AND cr.memory_namespace IS NOT DISTINCT FROM ?2 AND d.dependent_id = ANY(CAST(?3::text AS text[]))",
        workspace,
        namespace,
        &remaining_answer_deps,
    )?;
    if namespace.is_none() {
        let remaining_ws_answers: Vec<&str> = remaining_answer_deps
            .into_iter()
            .filter(|id| !visible_answer_deps.contains(*id))
            .collect();
        visible_answer_deps.extend(collect_matching_ids_1(
            db,
            "SELECT d.dependent_id FROM gf_dependencies d JOIN workspaces w ON w.capability_hash=d.source_id AND w.id=d.workspace WHERE d.workspace=?1 AND d.dependent_kind='answer' AND d.source_kind='principal' AND d.dependent_id IN (SELECT value FROM json_each(?2))",
            "SELECT d.dependent_id FROM gf_dependencies d JOIN workspaces w ON w.capability_hash=d.source_id AND w.id=d.workspace WHERE d.workspace=?1 AND d.dependent_kind='answer' AND d.source_kind='principal' AND d.dependent_id = ANY(CAST(?2::text AS text[]))",
            workspace,
            &remaining_ws_answers,
        )?);
    }
    let mut visible_principals = collect_matching_ids_2(
        db,
        "SELECT capability_hash FROM credentials WHERE workspace_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND capability_hash IN (SELECT value FROM json_each(?3))",
        "SELECT capability_hash FROM credentials WHERE workspace_id=?1 AND memory_namespace IS NOT DISTINCT FROM ?2 AND capability_hash = ANY(CAST(?3::text AS text[]))",
        workspace,
        namespace,
        &principal_ids,
    )?;
    if namespace.is_none() {
        let remaining_ws_principals: Vec<&str> = principal_ids
            .into_iter()
            .filter(|id| !visible_principals.contains(*id))
            .collect();
        visible_principals.extend(collect_matching_ids_1(
            db,
            "SELECT capability_hash FROM workspaces WHERE id=?1 AND capability_hash IN (SELECT value FROM json_each(?2))",
            "SELECT capability_hash FROM workspaces WHERE id=?1 AND capability_hash = ANY(CAST(?2::text AS text[]))",
            workspace,
            &remaining_ws_principals,
        )?);
    }

    let mut freshness = Freshness::default();
    for (kind, id, since) in candidates {
        let visible = match kind.as_str() {
            MEMORY => visible_memories.contains(&id),
            EMBEDDING => match id.strip_prefix(&memory_prefix) {
                Some(memory_id) => visible_memories.contains(memory_id),
                None => true,
            },
            ANSWER => {
                if let Some(request_hash) = id.strip_prefix(&repo_prefix) {
                    visible_answer_hashes.contains(request_hash)
                        || visible_answer_deps.contains(&id)
                } else if id.contains(':') {
                    false
                } else {
                    visible_answer_deps.contains(&id)
                }
            }
            PRINCIPAL => visible_principals.contains(&id),
            _ => true,
        };
        if !visible {
            continue;
        }
        freshness.stale_count += 1;
        *freshness.by_kind.entry(kind).or_default() += 1;
        match &freshness.oldest_since {
            Some(oldest) if *oldest <= since => {}
            _ => freshness.oldest_since = Some(since),
        }
    }
    Ok(freshness)
}

/// Map an evidence document id (`file:<path>`, `connector:<id>:<doc>`, or a
/// workspace-source link id) to the `(kind, id)` source it derives from.
pub fn origin_source(repository: &str, origin: &str) -> (&'static str, String) {
    match origin.strip_prefix("file:") {
        Some(path) => (FILE, file_id(repository, path)),
        None => (DOCUMENT, origin.to_string()),
    }
}

/// Workspace that owns a repository; empty when the repository is unknown.
pub fn workspace_of(db: &Connection, repository: &str) -> Result<String> {
    Ok(db
        .query_row(
            "SELECT workspace_id FROM repo_projects WHERE id=?",
            [repository],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// Connector document identifier as it appears in evidence documents.
pub fn connector_document_id(connector: &str, document: &str) -> String {
    format!("connector:{connector}:{document}")
}

/// Record a memory's dependencies from its saved `data` (repository file
/// paths under `dependencies`, workspace links under `evidence_links`,
/// connector documents under `native_sources`) and clear its stale marker.
pub fn record_memory(
    db: &Connection,
    workspace: &str,
    repository: &str,
    memory: &str,
    data: &serde_json::Value,
) -> Result<()> {
    let dependent = (MEMORY, memory);
    forget_dependent(db, workspace, dependent)?;
    for path in data["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
    {
        record_dependency(db, workspace, dependent, (FILE, &file_id(repository, path)))?;
    }
    for key in ["evidence_links", "native_sources"] {
        for origin in data[key].as_object().into_iter().flatten().map(|(k, _)| k) {
            let (kind, id) = origin_source(repository, origin);
            record_dependency(db, workspace, dependent, (kind, &id))?;
        }
    }
    clear_stale(db, workspace, MEMORY, memory)?;
    Ok(())
}

/// Record that a derived artifact depends on each evidence document it used
/// (by document id as produced by `memory::documents`).
pub fn record_document_dependencies<'a>(
    db: &Connection,
    workspace: &str,
    repository: &str,
    dependent: (&str, &str),
    origins: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    for origin in origins {
        let (kind, id) = origin_source(repository, origin);
        record_dependency(db, workspace, dependent, (kind, &id))?;
    }
    Ok(())
}

/// Record `graph_node → file` dependencies for every live node of a freshly
/// persisted episode and clear their stale markers: the projection is the
/// recomputation. Nodes whose `relpath` attribute is empty are skipped.
pub fn record_graph_episode(db: &Connection, workspace: &str, repository: &str) -> Result<usize> {
    let mut statement = db.prepare(
        "SELECT node_id,attributes FROM gf_nodes WHERE repository_id=? AND valid_to_episode IS NULL",
    )?;
    let nodes = statement
        .query_map([repository], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    clear_stale_prefix(db, workspace, GRAPH_NODE, &format!("{repository}:"))?;
    let mut entries: Vec<(String, String)> = Vec::new();
    for (node, attributes) in nodes {
        let attributes: serde_json::Value = serde_json::from_str(&attributes).unwrap_or_default();
        let Some(relpath) = attributes["relpath"].as_str().filter(|p| !p.is_empty()) else {
            continue;
        };
        entries.push((node_id(repository, &node), file_id(repository, relpath)));
    }
    if entries.is_empty() {
        return Ok(0);
    }
    let dependents: Vec<&str> = entries.iter().map(|(d, _)| d.as_str()).collect();
    forget_dependents_many(db, workspace, GRAPH_NODE, &dependents)?;
    let stamp = now();
    let mut insert = db.batch(
        "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES",
        6,
        " ON CONFLICT DO NOTHING",
    );
    for (dependent, file) in &entries {
        insert.push(params![workspace, GRAPH_NODE, dependent, FILE, file, stamp])?;
    }
    insert.flush()?;
    Ok(entries.len())
}

/// Incremental form of [`record_graph_episode`] for a persisted episode diff:
/// `inserted` are the `(node_id, relpath)` pairs of the nodes the episode
/// inserted, `closed` the node ids it closed, `unchanged_live` whether any
/// live node was carried over. Unchanged live nodes keep the dependency rows
/// recorded when they were inserted, so the cost follows the diff rather than
/// the repository. Stores whose live nodes predate the dependency index are
/// backfilled once through the full pass.
pub fn record_graph_nodes<'a>(
    db: &Connection,
    workspace: &str,
    repository: &str,
    inserted: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    closed: impl IntoIterator<Item = &'a str>,
    unchanged_live: bool,
) -> Result<usize> {
    let prefix = format!("{repository}:");
    if unchanged_live {
        let indexed: bool = match (db.engine(), next_prefix(&prefix)) {
            (crate::db::Engine::Sqlite, Some(upper)) => db.query_row(
                "SELECT EXISTS(SELECT 1 FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id>=? AND dependent_id<?)",
                params![workspace, GRAPH_NODE, prefix, upper],
                |r| r.get(0),
            )?,
            (crate::db::Engine::Postgres, Some(upper)) => db.query_row(
                "SELECT EXISTS(SELECT 1 FROM gf_dependencies WHERE workspace=?1 AND dependent_kind=?2 AND dependent_id COLLATE \"C\" >= ?3 AND dependent_id COLLATE \"C\" < ?4)",
                params![workspace, GRAPH_NODE, prefix, upper],
                |r| r.get(0),
            )?,
            (crate::db::Engine::Sqlite, None) => db.query_row(
                "SELECT EXISTS(SELECT 1 FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id>=?)",
                params![workspace, GRAPH_NODE, prefix],
                |r| r.get(0),
            )?,
            (crate::db::Engine::Postgres, None) => db.query_row(
                "SELECT EXISTS(SELECT 1 FROM gf_dependencies WHERE workspace=?1 AND dependent_kind=?2 AND dependent_id COLLATE \"C\" >= ?3)",
                params![workspace, GRAPH_NODE, prefix],
                |r| r.get(0),
            )?,
        };
        if !indexed {
            return record_graph_episode(db, workspace, repository);
        }
    }
    clear_stale_prefix(db, workspace, GRAPH_NODE, &prefix)?;
    let stamp = now();
    // Each closed or inserted node's rows are forgotten, then each inserted
    // node's `file` row recorded (a node listed twice keeps its last), in
    // multi-row statements: a projection touches every node of its files.
    let mut forgotten: Vec<String> = closed
        .into_iter()
        .map(|node| node_id(repository, node))
        .collect();
    let mut sources: Vec<(String, Option<&str>)> = Vec::new();
    let mut place = std::collections::HashMap::<String, usize>::new();
    for (node, relpath) in inserted {
        let dependent = node_id(repository, node);
        forgotten.push(dependent.clone());
        match place.get(&dependent) {
            Some(&at) => sources[at].1 = relpath,
            None => {
                place.insert(dependent.clone(), sources.len());
                sources.push((dependent, relpath));
            }
        }
    }
    if db.engine() == crate::db::Engine::Sqlite {
        let mut forget = db.prepare_cached(
            "DELETE FROM gf_dependencies WHERE workspace=? AND dependent_kind=? AND dependent_id=?",
        )?;
        for dependent in &forgotten {
            forget.execute(params![workspace, GRAPH_NODE, dependent])?;
        }
    }
    for chunk in forgotten
        .chunks(crate::db::Batch::ROWS)
        .filter(|_| db.engine() == crate::db::Engine::Postgres)
    {
        // One primary-key lookup per id, in one round trip
        // (`graphicle_forget_dependents` in functions.sql).
        db.query_row(
            "SELECT graphicle_forget_dependents(?, ?, CAST(?::text AS text[]))",
            params![workspace, GRAPH_NODE, crate::db::text_array(chunk)],
            |r| r.get::<_, i64>(0),
        )?;
    }
    let mut record = db.batch(
        "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES",
        6,
        " ON CONFLICT DO NOTHING",
    );
    let mut recorded = 0;
    for (dependent, relpath) in &sources {
        let Some(relpath) = relpath else {
            continue;
        };
        record.push(params![
            workspace,
            GRAPH_NODE,
            dependent,
            FILE,
            file_id(repository, relpath),
            stamp
        ])?;
        recorded += 1;
    }
    record.flush()?;
    Ok(recorded)
}

/// Record `chunk → file` dependencies for the chunks of one committed file and
/// clear their stale markers (the chunks were just rebuilt).
pub fn record_file_chunks(
    db: &Connection,
    workspace: &str,
    repository: &str,
    path: &str,
    sha256: &str,
) -> Result<usize> {
    record_repository_file_chunks(db, workspace, repository, &[(path, sha256)])
}

/// Batched form of [`record_file_chunks`] for many committed `(path, sha256)`
/// pairs of one repository: fetches chunk lines, inserts `chunk → file`
/// dependencies via [`crate::db::Batch`], and clears stale chunk markers in
/// bulk instead of issuing one statement per chunk. Chunks that earlier versions
/// of these files had leave neither dependencies nor stale markers behind.
pub fn record_repository_file_chunks(
    db: &Connection,
    workspace: &str,
    repository: &str,
    files: &[(&str, &str)],
) -> Result<usize> {
    if files.is_empty() {
        return Ok(0);
    }
    let wanted: BTreeMap<&str, &str> = files.iter().copied().collect();
    let paths: Vec<&str> = wanted.keys().copied().collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let query = if sqlite {
        "SELECT path,sha256,line FROM repo_chunks WHERE repository_id=? AND path IN (SELECT value FROM json_each(?))"
    } else {
        "SELECT path,sha256,line FROM repo_chunks WHERE repository_id=? AND path = ANY(CAST(?::text AS text[]))"
    };
    {
        let mut stmt = db.prepare_cached(query)?;
        for chunk in paths.chunks(crate::db::Batch::ROWS) {
            let arg = if sqlite {
                serde_json::json!(chunk).to_string()
            } else {
                crate::db::text_array(chunk)
            };
            let mut rows = stmt.query(params![repository, arg])?;
            while let Some(row) = rows.next()? {
                let path: String = row.get(0)?;
                let sha: String = row.get(1)?;
                let line: i64 = row.get(2)?;
                if wanted.get(path.as_str()).copied() == Some(sha.as_str()) {
                    entries.push((
                        chunk_id(repository, &path, line),
                        file_id(repository, &path),
                    ));
                }
            }
        }
    }
    let file_ids: Vec<String> = paths.iter().map(|p| file_id(repository, p)).collect();
    let existing_query = if sqlite {
        "SELECT dependent_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND dependent_kind=? AND source_id IN (SELECT value FROM json_each(?))"
    } else {
        "SELECT dependent_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND dependent_kind=? AND source_id = ANY(CAST(?::text AS text[]))"
    };
    let mut gone: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = db.prepare_cached(existing_query)?;
        for chunk in file_ids.chunks(crate::db::Batch::ROWS) {
            let arg = if sqlite {
                serde_json::json!(chunk).to_string()
            } else {
                crate::db::text_array(chunk)
            };
            let mut rows = stmt.query(params![workspace, FILE, CHUNK, arg])?;
            while let Some(row) = rows.next()? {
                gone.insert(row.get::<_, String>(0)?);
            }
        }
    }
    for (chunk, _) in &entries {
        gone.remove(chunk);
    }
    if !entries.is_empty() {
        let stamp = now();
        let mut insert = db.batch(
            "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES",
            6,
            " ON CONFLICT DO NOTHING",
        );
        let mut chunk_ids: Vec<&str> = Vec::with_capacity(entries.len());
        for (chunk, file) in &entries {
            insert.push(params![workspace, CHUNK, chunk, FILE, file, stamp])?;
            chunk_ids.push(chunk.as_str());
        }
        insert.flush()?;
        clear_stale_many(db, workspace, CHUNK, &chunk_ids)?;
    }
    if !gone.is_empty() {
        let gone_ids: Vec<String> = gone.into_iter().collect();
        forget_dependents_many(db, workspace, CHUNK, &gone_ids)?;
        clear_stale_many(db, workspace, CHUNK, &gone_ids)?;
    }
    Ok(entries.len())
}

/// Invalidate everything derived from a repository file that changed or was
/// removed through the sync/commit path.  Records nothing; the producers of the
/// derived artifacts own their dependency edges.
pub fn file_changed(
    db: &Connection,
    workspace: &str,
    repository: &str,
    path: &str,
    reason: &str,
) -> Result<Vec<(String, String)>> {
    let id = file_id(repository, path);
    invalidate_source(db, workspace, (FILE, &id), reason)
}

/// Batched form of [`file_changed`] for many changed or removed files of one
/// repository: discovers which files actually have dependency edges in batched
/// queries, walks only those via [`invalidate_source`], and clears any
/// `INCOMPLETE` markers for the rest in bulk.
pub fn files_changed(
    db: &Connection,
    workspace: &str,
    repository: &str,
    paths: &[String],
    reason: &str,
) -> Result<Vec<(String, String)>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = paths.iter().map(|p| file_id(repository, p)).collect();
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let query = if sqlite {
        "SELECT DISTINCT source_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND source_id IN (SELECT value FROM json_each(?))"
    } else {
        "SELECT DISTINCT source_id FROM gf_dependencies WHERE workspace=? AND source_kind=? AND source_id = ANY(CAST(?::text AS text[]))"
    };
    let mut with_dependents: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = db.prepare_cached(query)?;
        for chunk in ids.chunks(crate::db::Batch::ROWS) {
            let arg = if sqlite {
                serde_json::json!(chunk).to_string()
            } else {
                crate::db::text_array(chunk)
            };
            let mut rows = stmt.query(params![workspace, FILE, arg])?;
            while let Some(row) = rows.next()? {
                with_dependents.insert(row.get::<_, String>(0)?);
            }
        }
    }
    let mut marked = Vec::new();
    let mut without_dependents: Vec<&str> = Vec::new();
    for id in &ids {
        if with_dependents.contains(id) {
            marked.extend(invalidate_source(db, workspace, (FILE, id), reason)?);
        } else {
            without_dependents.push(id.as_str());
        }
    }
    // `incomplete_id(FILE, id)` equals `id`, so clearing any stale incomplete
    // marker for files with no recorded dependents matches `invalidate_source`.
    clear_stale_many(db, workspace, INCOMPLETE, &without_dependents)?;
    marked.sort();
    marked.dedup();
    Ok(marked)
}

/// Invalidate everything derived from a connector document.
pub fn document_changed(
    db: &Connection,
    workspace: &str,
    document: &str,
    reason: &str,
) -> Result<Vec<(String, String)>> {
    invalidate_source(db, workspace, (DOCUMENT, document), reason)
}

/// A principal's permissions changed: invalidate cached answers/context recorded
/// against that principal and mark every artifact scoped to the revoked
/// sources stale.
pub fn permissions_changed(
    db: &Connection,
    workspace: &str,
    principal: Option<&str>,
    revoked_sources: &[String],
    reason: &str,
) -> Result<Vec<(String, String)>> {
    let mut marked = match principal {
        Some(principal) => invalidate_source(db, workspace, (PRINCIPAL, principal), reason)?,
        None => Vec::new(),
    };
    for source in revoked_sources {
        marked.extend(invalidate_source(db, workspace, (SOURCE, source), reason)?);
    }
    marked.sort();
    marked.dedup();
    Ok(marked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db
    }

    #[test]
    fn transitive_invalidation_marks_every_dependent_once() {
        let db = db();
        record_dependency(&db, "w", (CHUNK, "c1"), (FILE, "f")).unwrap();
        record_dependency(&db, "w", (EMBEDDING, "e1"), (CHUNK, "c1")).unwrap();
        record_dependency(&db, "w", (GRAPH_NODE, "n1"), (FILE, "f")).unwrap();
        record_dependency(&db, "w", (SUMMARY, "s1"), (GRAPH_NODE, "n1")).unwrap();
        record_dependency(&db, "w", (SUMMARY, "s1"), (EMBEDDING, "e1")).unwrap();
        // A cycle must terminate.
        record_dependency(&db, "w", (FILE, "f"), (SUMMARY, "s1")).unwrap();
        let marked = invalidate_source(&db, "w", (FILE, "f"), "edited").unwrap();
        assert_eq!(marked.len(), 4);
        assert!(is_stale(&db, "w", SUMMARY, "s1").unwrap());
        assert!(!is_stale(&db, "w", FILE, "f").unwrap());
        assert!(!is_stale(&db, "other", SUMMARY, "s1").unwrap());
        let f = freshness(&db, "w").unwrap();
        assert_eq!(f.stale_count, 4);
        assert_eq!(f.by_kind[SUMMARY], 1);
        assert!(f.oldest_since.is_some());
        assert!(clear_stale(&db, "w", SUMMARY, "s1").unwrap());
        assert_eq!(freshness(&db, "w").unwrap().stale_count, 3);
        assert!(freshness(&db, "other").unwrap().is_fresh());
    }

    #[test]
    fn over_limit_invalidation_is_not_reported_as_complete() {
        let db = db();
        // 100,001 dependents of one file, in multi-row inserts both SQLite
        // and PostgreSQL run (no `printf`, which PostgreSQL lacks).
        let row =
            |n: u32| format!("('w','chunk','chunk-{n:06}','file','f','2026-11-12T00:00:00Z')");
        for start in (1..=100_001).step_by(1000) {
            let rows = (start..(start + 1000).min(100_002))
                .map(row)
                .collect::<Vec<_>>()
                .join(",");
            db.execute_batch(&format!(
                "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES {rows}"
            ))
            .unwrap();
        }

        // The change goes on: the walk stops at the limit and the source is
        // marked, so freshness does not report the store as fresh.
        let marked = invalidate_source(&db, "w", (FILE, "f"), "edited").unwrap();
        assert_eq!(marked.len(), WALK_LIMIT);
        assert!(is_stale(&db, "w", INCOMPLETE, "f").unwrap());
        let fresh = freshness(&db, "w").unwrap();
        assert!(!fresh.is_fresh());
        assert_eq!(fresh.by_kind.get(INCOMPLETE), Some(&1));

        // A later walk from the same source that finishes clears the marker.
        db.execute(
            "DELETE FROM gf_dependencies WHERE workspace='w' AND dependent_id>'chunk-050000'",
            [],
        )
        .unwrap();
        let marked = invalidate_source(&db, "w", (FILE, "f"), "edited again").unwrap();
        assert_eq!(marked.len(), 50_000);
        assert!(!is_stale(&db, "w", INCOMPLETE, "f").unwrap());
    }

    #[test]
    fn incomplete_markers_are_kept_per_kind_of_source() {
        let db = db();
        let document = connector_document_id("c", "d");
        let marker = incomplete_id(DOCUMENT, &document);
        // A document walk that stopped at the limit.
        mark_stale(&db, "w", INCOMPLETE, &marker, "edited").unwrap();
        // Every repository's freshness counts it.
        let repo = repository_freshness(&db, "w", "r1").unwrap();
        assert_eq!(repo.by_kind.get(INCOMPLETE), Some(&1));
        // A finished walk from the permission source with the same id leaves
        // the document's marker alone.
        invalidate_source(&db, "w", (SOURCE, &document), "acl").unwrap();
        assert!(is_stale(&db, "w", INCOMPLETE, &marker).unwrap());
        // A finished walk from the document clears it.
        invalidate_source(&db, "w", (DOCUMENT, &document), "edited again").unwrap();
        assert!(!is_stale(&db, "w", INCOMPLETE, &marker).unwrap());
        assert_eq!(incomplete_id(FILE, "r1:a.rs"), "r1:a.rs");
    }

    #[test]
    fn prefix_clearing_is_repository_scoped() {
        let db = db();
        mark_stale(&db, "w", GRAPH_NODE, "r1:a", "x").unwrap();
        mark_stale(&db, "w", GRAPH_NODE, "r1:b", "x").unwrap();
        mark_stale(&db, "w", GRAPH_NODE, "r2:a", "x").unwrap();
        assert_eq!(clear_stale_prefix(&db, "w", GRAPH_NODE, "r1:").unwrap(), 2);
        assert_eq!(freshness(&db, "w").unwrap().stale_count, 1);
        assert_eq!(repository_freshness(&db, "w", "r2").unwrap().stale_count, 1);
        assert_eq!(repository_freshness(&db, "w", "r1").unwrap().stale_count, 0);
    }
}
