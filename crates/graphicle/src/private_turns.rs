//! Stored turns whose prompt was private in full. Earlier releases dropped
//! the `<private>` text of such a prompt and stored the rest of the turn: the
//! answer and the tool output, which say what the prompt asked. Capture no
//! longer stores these turns; this pass removes those already stored, once,
//! when the store is opened.
//!
//! A turn is recognised by what it holds: its prompt line is empty and its
//! capture policy records at least one dropped span. A turn that a reviewed
//! or retired memory cites is kept and marked, because a person decided about
//! that memory. The rest go through certified deletion with one receipt per
//! project, `requested_by` `upgrade`. Unlike a deletion someone asks for, it
//! removes no record merely because it was made while the turns were visible,
//! only what cites or names them; what an answer quoted without naming its
//! source is reported by the receipt's text scan.
use crate::db::{Connection, params};
use crate::deletion::{self, Scope};
use crate::store::{Principal, Store, repo, rows, s};
use crate::{Result, capture};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// How a turn with an empty prompt begins, and one with nothing else.
const EMPTY_PROMPT: &str = "user: ";
/// In the capture policy of a turn this pass looked at and kept.
const KEPT: &str = "private_prompt_kept";

/// Turns that may need the pass: `(connector, repository, document,
/// metadata)`, read by the head of their text only.
fn candidates(db: &Connection, limit: usize) -> Result<Vec<Value>> {
    if !crate::store::table_exists(db, "am_connector_docs")? {
        return Ok(Vec::new());
    }
    rows(
        db,
        &format!(
            "SELECT d.connector_id,c.repository_id,d.id,d.metadata FROM am_connector_docs d JOIN am_connectors c ON c.id=d.connector_id WHERE c.kind='jsonl' AND c.name=? AND (substr(d.content,1,7)=? OR d.content=?) AND d.metadata NOT LIKE ? ORDER BY d.connector_id,d.id LIMIT {limit}"
        ),
        params![
            capture::CONNECTOR_NAME,
            format!("{EMPTY_PROMPT}\n"),
            EMPTY_PROMPT,
            format!("%\"{KEPT}\"%")
        ],
    )
}

fn policy(metadata: &Value) -> &Value {
    &metadata["provider_metadata"]["capture_policy"]
}

/// The sources that memories a person decided about cite, in any revision.
fn cited(db: &Connection, repository: &str) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for row in rows(
        db,
        "SELECT r.data FROM repo_memory_revisions r JOIN repo_memories m ON m.id=r.memory_id WHERE m.repository_id=? AND m.state IN ('reviewed','retired')",
        [repository],
    )? {
        let mut revision: Value = serde_json::from_str(s(&row, "data"))?;
        crate::store::decode(&mut revision, "data")?;
        for field in ["native_sources", "evidence_links"] {
            if let Some(sources) = revision["data"][field].as_object() {
                out.extend(sources.keys().cloned());
            }
        }
    }
    Ok(out)
}

/// Mark a kept turn, in its row only: its text and version stay.
fn keep(db: &Connection, turn: &Value, mut metadata: Value) -> Result<()> {
    if !metadata.is_object() {
        metadata = json!({});
    }
    if !metadata["provider_metadata"].is_object() {
        metadata["provider_metadata"] = json!({});
    }
    if !policy(&metadata).is_object() {
        metadata["provider_metadata"]["capture_policy"] = json!({});
    }
    metadata["provider_metadata"]["capture_policy"][KEPT] = json!(true);
    db.execute(
        "UPDATE am_connector_docs SET metadata=? WHERE connector_id=? AND id=?",
        params![metadata.to_string(), s(turn, "connector_id"), s(turn, "id")],
    )?;
    Ok(())
}

/// See the module documentation. Returns how many turns were removed. A
/// backup of the store is taken before the first removal
/// ([`Store::backup_before_upgrade`]); without one nothing is removed.
pub(crate) fn forget_stored(store: &Store) -> Result<usize> {
    if store.read(|db| candidates(db, 1))?.is_empty() {
        return Ok(0);
    }
    store.backup_before_upgrade()?;
    let removed = store.transaction(|db| {
        let mut found: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        let mut decided: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for turn in candidates(db, 100_000)? {
            let (connector, repository) = (s(&turn, "connector_id"), s(&turn, "repository_id"));
            let metadata: Value = serde_json::from_str(s(&turn, "metadata")).unwrap_or(Value::Null);
            if !decided.contains_key(repository) {
                decided.insert(repository.to_string(), cited(db, repository)?);
            }
            let source = crate::invalidation::connector_document_id(connector, s(&turn, "id"));
            let private = policy(&metadata)["private_spans_dropped"]
                .as_u64()
                .is_some_and(|dropped| dropped > 0);
            if !private || decided[repository].contains(&source) {
                keep(db, &turn, metadata)?;
                continue;
            }
            found
                .entry((repository.to_string(), connector.to_string()))
                .or_default()
                .insert(s(&turn, "id").to_string());
        }
        let mut removed = 0;
        for ((repository, connector), documents) in found {
            let workspace = crate::invalidation::workspace_of(db, &repository)?;
            let p = Principal::shared(&workspace, "upgrade", "", "owner");
            let project = repo(db, &p, &repository)?;
            let listed: Vec<String> = documents.into_iter().collect();
            for batch in listed.chunks(deletion::MAX_SCOPE_DOCUMENTS) {
                let scope = Scope::document_set(&connector, batch.iter().cloned().collect());
                crate::maintenance::forget_documents(
                    db,
                    &p,
                    &project,
                    &scope,
                    "source.forget",
                    Some(
                        &json!({"rule":"prompt_private_in_full","removed":"what_names_the_turns"}),
                    ),
                    crate::maintenance::Covers::Named,
                )?;
                removed += batch.len();
            }
        }
        Ok(removed)
    })?;
    if removed > 0 {
        deletion::checkpoint(store)?;
    }
    Ok(removed)
}
