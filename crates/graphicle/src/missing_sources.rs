//! Reviewed memory whose cited source is gone from the project.
//!
//! A deleted file has no current version to compare or to quote, so a memory
//! that rests on it stays withheld, and nothing a model writes can change
//! that. A person can: `learning.confirm` states that the memory still holds,
//! and approving a refresh draft with `confirm_missing_sources` states it for
//! the parts the refresh kept. Both need approve permission and must name
//! every missing source, so nobody confirms one they were not shown. The
//! memory then no longer depends on the source; its id, its last hash, who
//! confirmed and why stay in `data.confirmed_without_source`.
//!
//! Only files, and the workspace links earlier versions stored, are handled
//! here. A memory that cites a connector document the caller cannot read is
//! not listed for them at all, and a deleted document looks the same as one
//! that is no longer shared.
use crate::db::Connection;
use crate::store::{Store, repo, s};
use crate::{Error, Result, memory, now, string};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The sources `memory` (its `id` and decoded `data`) is withheld for and the
/// project no longer has: `{id, sha256}` each, the hash being the version it
/// was reviewed against. A file whose cited code moved unchanged to another
/// file is not missing, nor is one whose code graph is still to be built.
pub fn find(
    db: &Connection,
    repository: &str,
    memory: &Value,
    documents: &[Value],
) -> Result<Vec<Value>> {
    let data = &memory["data"];
    let live: BTreeSet<&str> = documents.iter().map(|d| s(d, "id")).collect();
    let mut found = Vec::new();
    for (key, sha) in data["dependencies"].as_object().into_iter().flatten() {
        let id = format!("file:{key}");
        if live.contains(id.as_str()) {
            continue;
        }
        let mut only = json!({"dependencies":{},"notes":{}});
        only["dependencies"][key] = sha.clone();
        for field in ["symbols", "symbol_files"] {
            if let Some(value) = data.get(field) {
                only[field] = value.clone();
            }
        }
        let reasons =
            memory::reasons(db, repository, memory["id"].as_str(), &only, documents, &[])?;
        if !reasons.is_empty()
            && !reasons
                .iter()
                .any(|reason| reason.starts_with("projection_pending"))
        {
            found.push(json!({"id":id,"sha256":sha}));
        }
    }
    for (id, link) in data["evidence_links"].as_object().into_iter().flatten() {
        if !live.contains(id.as_str()) {
            found.push(json!({"id":id,"sha256":link["sha256"]}));
        }
    }
    Ok(found)
}

/// Whether `missing` (from [`find`]) holds the source `id`.
pub fn holds(missing: &[Value], id: &str) -> bool {
    missing.iter().any(|source| s(source, "id") == id)
}

fn listed(missing: &[Value]) -> String {
    missing
        .iter()
        .map(|source| s(source, "id"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Check that `args[field]` names exactly the `missing` sources.
fn named(args: &Value, field: &str, missing: &[Value]) -> Result<()> {
    // Anything but a list of ids names nothing.
    let given: Option<BTreeSet<&str>> = args[field]
        .as_array()
        .and_then(|ids| ids.iter().map(Value::as_str).collect());
    let expected: BTreeSet<&str> = missing.iter().map(|source| s(source, "id")).collect();
    if given == Some(expected) {
        return Ok(());
    }
    Err(Error::conflict(format!(
        "The project no longer has these sources: {}. If the text still holds without them, name each of them in {field}",
        listed(missing)
    )))
}

/// Move `missing` out of what the memory depends on, into the record of what
/// a person confirmed it without.
fn release(data: &mut Value, missing: &[Value], args: &Value) -> Result<()> {
    for source in missing {
        let id = s(source, "id");
        if let Some(path) = id.strip_prefix("file:")
            && let Some(files) = data["dependencies"].as_object_mut()
        {
            files.remove(path);
        }
        if let Some(links) = data["evidence_links"].as_object_mut() {
            links.remove(id);
        }
    }
    let paths: BTreeSet<String> = missing
        .iter()
        .filter_map(|source| s(source, "id").strip_prefix("file:"))
        .map(str::to_string)
        .collect();
    crate::symbols::release(data, &paths);
    if !data["confirmed_without_source"].is_array() {
        data["confirmed_without_source"] = json!([]);
    }
    let record = data["confirmed_without_source"].as_array_mut().unwrap();
    for source in missing {
        record.push(json!({"id":source["id"],"sha256":source["sha256"],
            "maintainer":string(args,"maintainer",100)?,"reason":string(args,"reason",2000)?,
            "at":now()}));
    }
    Ok(())
}

/// Before a refresh draft that lists `missing_sources` is approved: a source
/// that came back unchanged is a dependency again, and the others need the
/// reviewer's `confirm_missing_sources`.
pub(crate) fn approve(data: &mut Value, documents: &[Value], args: &Value) -> Result<()> {
    let Some(missing) = data
        .as_object_mut()
        .and_then(|fields| fields.remove("missing_sources"))
    else {
        return Ok(());
    };
    let mut gone = Vec::new();
    for source in missing.as_array().into_iter().flatten() {
        let id = s(source, "id");
        let now = id
            .strip_prefix("file:")
            .and_then(|path| Some((path, documents.iter().find(|d| s(d, "id") == id)?)));
        match now {
            None => gone.push(source.clone()),
            Some((path, doc)) if doc["sha256"] == source["sha256"] => {
                data["dependencies"][path] = source["sha256"].clone();
            }
            Some(_) => {
                return Err(Error::conflict(format!(
                    "{id} is in the project again with other text; regenerate the draft before approval"
                )));
            }
        }
    }
    if gone.is_empty() {
        return Ok(());
    }
    named(args, "confirm_missing_sources", &gone)?;
    release(data, &gone, args)
}

impl Store {
    /// `learning.confirm` (approve): the member states that a reviewed memory
    /// still holds although the project no longer has the sources
    /// `missing_sources` names (all of them, by id). Saves a new revision
    /// with the same text. A memory that is also withheld for another reason,
    /// such as a changed file, needs a refresh instead.
    pub fn confirm_memory(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace, token, "approve", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            let identifier = s(&repository, "id");
            let documents = memory::documents(db, &repository, p)?;
            let memories =
                memory::list_of_scoped(db, &repository, &documents, false, p.memory_scope())?;
            let current = memories
                .iter()
                .find(|m| s(m, "id") == s(args, "memory_id"))
                .ok_or_else(|| Error::bad("Memory unavailable"))?;
            if current["revision"] != args["expected_revision"] || current["state"] != "reviewed" {
                return Err(Error::conflict("Select the current reviewed revision"));
            }
            let missing = find(db, identifier, current, &documents)?;
            if missing.is_empty() {
                return Err(Error::bad(
                    "No source of this memory is known to be missing; if it is stale, sync the project or refresh the memory",
                ));
            }
            named(args, "missing_sources", &missing)?;
            let mut data = current["data"].clone();
            release(&mut data, &missing, args)?;
            let left = memory::reasons(
                db,
                identifier,
                current["id"].as_str(),
                &data,
                &documents,
                &memories,
            )?;
            if !left.is_empty() {
                return Err(Error::conflict(format!(
                    "The memory is also withheld for {}; refresh it, and confirm the missing sources when the draft is approved",
                    left.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                )));
            }
            memory::save_scoped(
                db,
                identifier,
                p.memory_scope(),
                current["id"].as_str(),
                current["revision"].as_i64(),
                s(current, "kind"),
                s(current, "title"),
                s(current, "body"),
                "reviewed",
                &data,
            )
        })
    }
}
