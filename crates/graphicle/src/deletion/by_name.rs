//! Deletions that take only what names a document, for clean-ups that nobody
//! asked for one document at a time: the text of documents their provider
//! deleted ([`erase_absent`]) and stored turns of private prompts
//! ([`forget_naming`]).
use super::{
    IDS_PER_SCAN, SINCE_VISIBLE, ScanScope, Scope, delete_rowids, erase_rows, instr_query,
    joined_text, names_any, quote, select_rowids, tables,
};
use crate::Result;
use crate::db::{Connection, params, params_from_iter};
use crate::store::{rows, s};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Delete the records of [`SINCE_VISIBLE`] whose text names a document in
/// `scope`, whenever they were made: the answers, jobs and reports that cite
/// it. Counted per kind.
pub(crate) fn forget_naming(db: &Connection, repository: &str, scope: &Scope) -> Result<Value> {
    let ids = scope.sources();
    let existing: BTreeSet<String> = rows(
        db,
        "SELECT id FROM am_connector_docs WHERE connector_id=?",
        [&scope.connector],
    )?
    .iter()
    .map(|r| format!("{}{}", scope.prefix(), s(r, "id")))
    .collect();
    let catalog = tables(db)?;
    let mut out = BTreeMap::new();
    for (name, table, _) in SINCE_VISIBLE {
        if *name == "model_cache" {
            // Replies are cached without naming their sources, and are only a
            // cache: all of the project's go.
            let all = db.execute(
                "DELETE FROM am_model_cache WHERE repository_id=?",
                [repository],
            )?;
            out.insert(*name, all);
            continue;
        }
        let Some(table) = catalog.iter().find(|t| t.name == *table) else {
            continue;
        };
        let joined = joined_text(table);
        let mut found = Vec::new();
        for chunk in ids.chunks(IDS_PER_SCAN) {
            let (sql, values) = instr_query(
                table,
                &format!("rowid,{joined}"),
                chunk,
                ScanScope::Column("repository_id", repository),
                None,
            );
            found.extend(select_rowids(db, &sql, params_from_iter(values), |text| {
                names_any(text, chunk, &existing)
            })?);
        }
        found.sort_unstable();
        found.dedup();
        out.insert(*name, delete_rowids(db, &quote(&table.name), &found)?);
    }
    Ok(json!(out))
}

/// Erase the stored text of documents their provider deleted, or an import
/// listed in `deleted_ids`: such a document is hidden at once, but its text
/// and versions stay stored until this runs (`storage.prune`) or
/// `source.forget` names it. What was computed from it alone goes with it;
/// memories citing it stay, withheld as before, because people wrote or
/// approved them. No tombstone: a document the provider brings back is
/// imported again. Returns the erased documents as `connector:<id>:<document>`.
pub(crate) fn erase_absent(
    db: &Connection,
    workspace: &str,
    repository: &str,
) -> Result<BTreeSet<String>> {
    let mut absent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows(
        db,
        "SELECT d.connector_id,d.id FROM am_connector_docs d JOIN am_connectors c ON c.id=d.connector_id WHERE c.repository_id=? AND d.present=0",
        [repository],
    )? {
        absent
            .entry(s(&row, "connector_id").to_string())
            .or_default()
            .insert(s(&row, "id").to_string());
    }
    let mut erased = BTreeSet::new();
    for (connector, documents) in absent {
        let scope = Scope::document_set(&connector, documents);
        if let Some(mut cached) = crate::cached_texts::Texts::when_cached() {
            cached.sources(db, repository, &scope)?;
            cached.remove()?;
        }
        forget_passages(db, workspace, repository, &scope)?;
        for source in scope.sources() {
            crate::observer::forget_source(db, workspace, repository, &source)?;
            erased.insert(source);
        }
        erase_rows(db, repository, &scope)?;
    }
    Ok(erased)
}

/// Delete the vectors, extraction reads and mention links computed from the
/// documents in `scope`, with the vectors' dependency-index entries.
fn forget_passages(
    db: &Connection,
    workspace: &str,
    repository: &str,
    scope: &Scope,
) -> Result<()> {
    use crate::invalidation::{self, EMBEDDING};
    for row in rows(
        db,
        "SELECT DISTINCT identity FROM am_vectors WHERE repository_id=? AND identity NOT LIKE 'memory:%'",
        [repository],
    )? {
        let identity = s(&row, "identity");
        if !scope.passage(identity) {
            continue;
        }
        db.execute(
            "DELETE FROM am_vectors WHERE repository_id=? AND identity=?",
            params![repository, identity],
        )?;
        let key = format!("{repository}:{identity}");
        invalidation::forget_dependent(db, workspace, (EMBEDDING, &key))?;
        invalidation::clear_stale(db, workspace, EMBEDDING, &key)?;
    }
    for (table, column) in [
        ("am_document_reads", "source_id"),
        ("gf_doc_links", "document_id"),
        ("gf_doc_link_sources", "document_id"),
        ("gf_doc_mention_baselines", "document_id"),
    ] {
        let found = select_rowids(
            db,
            &format!("SELECT rowid,{column} FROM {table} WHERE repository_id=?"),
            [repository],
            |v| scope.source(v),
        )?;
        delete_rowids(db, table, &found)?;
    }
    Ok(())
}
