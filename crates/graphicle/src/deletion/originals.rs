//! Original files of forgotten documents that earlier releases stored again.
//! When a forgotten document was synced or imported once more, they left its
//! text out as they should and kept its file. No later release stores such a
//! file; this pass removes those already stored when the store is opened,
//! with one receipt per project, `requested_by` `upgrade`. No backup is taken
//! before it: the file was to be gone.
use crate::connectors::{forgotten_here, namesakes};
use crate::db::{Connection, params};
use crate::store::{Principal, Store, rows, s};
use crate::{Result, deletion};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The stored files whose document the store does not hold, in projects where
/// something was forgotten. Few or none: a file is stored with its document.
const WITHOUT_DOCUMENT: &str = "SELECT o.repository_id,o.connector_id,o.source_id,o.sha256,c.kind,c.name FROM am_original_documents o JOIN am_connectors c ON c.id=o.connector_id \
     WHERE o.repository_id IN (SELECT t.repository_id FROM am_forgotten_sources f JOIN am_connectors t ON t.id=f.connector_id) \
     AND NOT EXISTS (SELECT 1 FROM am_connector_docs d WHERE d.connector_id=o.connector_id AND d.id=substr(o.source_id,length('connector:'||o.connector_id||':')+1)) \
     ORDER BY o.repository_id,o.source_id,o.sha256";

/// The files to remove.
fn left(db: &Connection) -> Result<Vec<Value>> {
    let mut found = Vec::new();
    for row in rows(db, WITHOUT_DOCUMENT, [])? {
        let prefix = format!("connector:{}:", s(&row, "connector_id"));
        let Some(document) = s(&row, "source_id").strip_prefix(&prefix) else {
            continue;
        };
        let connector = json!({"id":row["connector_id"],"repository_id":row["repository_id"],"name":row["name"]});
        // Only file imports look at the sources of the same name.
        let others = match s(&row, "kind") {
            "jsonl" => namesakes(db, &connector)?,
            _ => Vec::new(),
        };
        if forgotten_here(db, &connector, &others, &json!({"id":document}))? {
            found.push(row);
        }
    }
    Ok(found)
}

/// See the module documentation. Returns how many files were removed.
pub(crate) fn remove_left(store: &Store) -> Result<usize> {
    if store.read(|db| left(db))?.is_empty() {
        return Ok(0);
    }
    let removed = store.transaction(|db| {
        let mut projects: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in left(db)? {
            db.execute(
                "DELETE FROM am_original_documents WHERE repository_id=? AND source_id=? AND sha256=?",
                params![s(&row, "repository_id"), s(&row, "source_id"), s(&row, "sha256")],
            )?;
            projects
                .entry(s(&row, "repository_id").to_string())
                .or_default()
                .push(format!(
                    "original:{}@{}",
                    s(&row, "source_id"),
                    s(&row, "sha256")
                ));
        }
        let remaining = left(db)?;
        for (project, files) in &projects {
            let workspace = crate::invalidation::workspace_of(db, project)?;
            deletion::rows_receipt(
                db,
                &Principal::shared(&workspace, "upgrade", "", "owner"),
                project,
                "storage.prune",
                "storage",
                json!({"rule":"original_of_a_forgotten_document"}),
                json!({"am_original_documents":files.len()}),
                files,
                json!({"am_original_documents":remaining.iter().filter(|row| s(row, "repository_id") == project).count()}),
                false,
            )?;
        }
        Ok(projects.values().map(Vec::len).sum::<usize>())
    })?;
    deletion::checkpoint(store)?;
    Ok(removed)
}
