//! A reviewed memory whose code symbol was renamed gets a draft that links the
//! new name (`learning.relink`). It is never linked by itself: the draft waits
//! for a member's review like any other, and until then the memory stays
//! withheld.
//!
//! A rename is read from the bytes alone, and only when it is clear: the text
//! of the old symbol, as the memory cited it, with its name replaced
//! everywhere, is exactly the text of one symbol of the same kind and
//! container in the same file, which that file did not hold before. Code that
//! changed in any other way or moved to another file, two candidates, a class
//! whose members are symbols of their own (only its first lines would be
//! compared), or an old name that is still defined gives no draft: that is a
//! change a person has to read, and a refresh is the way to do it. The draft
//! keeps the memory's text as written, so the reviewer sees where the old name
//! stands.
use crate::db::{Connection, params};
use crate::store::{Principal, Store, one, repo, s};
use crate::{Error, Result, memory, string, symbols};
use graphicle_memory::graph::span;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Shortest old and new name taken for a rename: `f` or `id` stand for too
/// many things.
const MIN_NAME: usize = 3;
/// The last part of a qualified name.
fn tail(qualified: &str) -> &str {
    qualified.rsplit(['.', ':', '#', '/']).next().unwrap_or("")
}

/// `text` with every whole-word `from` as `to`.
fn renamed(text: &str, from: &str, to: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices(from) {
        let end = at + from.len();
        if text[..at].chars().next_back().is_some_and(word)
            || text[end..].chars().next().is_some_and(word)
        {
            continue;
        }
        out.push_str(&text[done..at]);
        out.push_str(to);
        done = end;
    }
    out.push_str(&text[done..]);
    out
}

/// What the symbol of the link `entry`, cited from the file at `sha`, is called
/// in that file now, when it was clearly renamed.
fn successor(
    db: &Connection,
    repository: &str,
    entry: &Value,
    sha: &str,
    documents: &[Value],
) -> Result<Option<symbols::Live>> {
    let identity = &entry["identity"];
    let (path, qualified) = (s(identity, "relpath"), s(identity, "qualified_name"));
    let old = tail(qualified);
    let (Some(start), Some(end)) = (entry["byte_start"].as_u64(), entry["byte_end"].as_u64())
    else {
        return Ok(None);
    };
    let Some(doc) = documents
        .iter()
        .find(|d| d["source_kind"] == "repository_file" && s(d, "path") == path)
        .filter(|_| old.chars().count() >= MIN_NAME)
    else {
        return Ok(None);
    };
    // The file as the memory cited it; an old version may have been pruned.
    let Some(cited) = one(
        db,
        "SELECT content FROM repo_objects WHERE repository_id=? AND sha256=?",
        params![repository, sha],
    )?
    else {
        return Ok(None);
    };
    let Some(before) = s(&cited, "content").get(start as usize..end as usize) else {
        return Ok(None);
    };
    let content = s(doc, "content");
    let rows = symbols::in_file(db, repository, path)?;
    if rows
        .iter()
        .any(|row| row.identity.qualified_name == qualified || row.sha256 != s(doc, "sha256"))
    {
        return Ok(None);
    }
    let starts = span::line_starts(content);
    let container = |name: &str| name[..name.len() - tail(name).len()].to_string();
    let mut found = None;
    for row in &rows {
        let name = row.identity.qualified_name.as_str();
        let new = tail(name);
        // Trailing blank lines belong to what follows a symbol.
        let now = content[row.range(&starts, content.len())].trim_end();
        if row.identity.kind != s(identity, "kind")
            || container(name) != container(qualified)
            || new.chars().count() < MIN_NAME
            || renamed(before, old, new).trim_end() != now
            || s(&cited, "content").contains(now)
            || rows.iter().any(|other| {
                other
                    .identity
                    .qualified_name
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with(['.', ':', '#', '/']))
            })
        {
            continue;
        }
        if found.is_some() {
            return Ok(None);
        }
        found = Some(row.clone());
    }
    Ok(found)
}

/// The draft that links `current`, a stale reviewed memory, to the new names
/// of its renamed symbols; `None` when any of its reasons is something else.
fn draft(
    db: &Connection,
    repository: &Value,
    p: &Principal,
    current: &Value,
    documents: &[Value],
    memories: &[Value],
) -> Result<Option<Value>> {
    let identifier = s(repository, "id");
    let reasons: Vec<&str> = current["stale_reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let missing: BTreeSet<&str> = reasons
        .iter()
        .filter_map(|reason| reason.strip_prefix("symbol_missing:"))
        .collect();
    if missing.len() < reasons.len() {
        return Ok(None);
    }
    let old = &current["data"];
    let links = || old["symbols"].as_array().into_iter().flatten();
    let mut data = old.clone();
    let mut renames: Vec<Value> = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in links() {
        let from = s(entry, "stable_id");
        if !missing.contains(from) || !seen.insert(from) {
            continue;
        }
        let path = s(&entry["identity"], "relpath");
        let sha = s(&old["dependencies"], path);
        let Some(row) = successor(db, identifier, entry, sha, documents)? else {
            return Ok(None);
        };
        if renames.iter().any(|r| r["to"] == row.stable_id) {
            return Ok(None);
        }
        renames.push(json!({"from":from,"to":row.stable_id,"path":path,
            "old_name":entry["identity"]["qualified_name"],"name":row.identity.qualified_name}));
    }
    // A missing symbol without a link of its own (a quote pinned later).
    if renames.len() < missing.len() || renames.is_empty() {
        return Ok(None);
    }
    let paths: BTreeSet<String> = renames.iter().map(|r| s(r, "path").to_string()).collect();
    let in_paths = |id: &str| id.strip_prefix("file:").is_some_and(|p| paths.contains(p));
    // The quotes from the renamed files, as the code reads now.
    let mut quotes = Vec::new();
    for quote in data["evidence"].as_array_mut().into_iter().flatten() {
        if !in_paths(s(quote, "id")) {
            continue;
        }
        let content = documents
            .iter()
            .find(|d| d["id"] == quote["id"])
            .map_or("", |d| s(d, "content"));
        if !content.contains(s(quote, "quote")) {
            let text = renames
                .iter()
                .filter(|r| s(quote, "id").strip_prefix("file:") == Some(s(r, "path")))
                .fold(s(quote, "quote").to_string(), |text, r| {
                    renamed(&text, tail(s(r, "old_name")), tail(s(r, "name")))
                });
            quote["quote"] = json!(text);
        }
        quotes.push(quote.clone());
    }
    // Everything else the memory rests on stays as it was cited; the renamed
    // files are cited anew, which checks every quote against the code.
    let Ok(cited) = memory::dependencies(db, identifier, &quotes, documents) else {
        return Ok(None);
    };
    symbols::release(&mut data, &paths);
    if let Some(files) = data["dependencies"].as_object_mut() {
        files.retain(|path, _| !paths.contains(path));
        files.extend(
            cited["dependencies"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    symbols::carry(&mut data, &cited, &paths);
    // The new links, and those of the same files that are still current.
    let mut named: BTreeSet<&str> = renames.iter().map(|r| s(r, "to")).collect();
    named.extend(
        links()
            .filter(|entry| {
                paths.contains(s(&entry["identity"], "relpath"))
                    && !missing.contains(s(entry, "stable_id"))
            })
            .map(|entry| s(entry, "stable_id")),
    );
    let named: Vec<Value> = named.iter().map(|id| json!({"stable_id":id})).collect();
    if symbols::name(db, identifier, &named, documents, &mut data).is_err() {
        return Ok(None);
    }
    data["authority"] = json!("unreviewed_symbol_link");
    data["refresh_target"] = json!({"id":current["id"],"revision":current["revision"]});
    data["renamed_symbols"] = json!(renames);
    data["warnings"] = json!(
        renames
            .iter()
            .map(|r| format!(
                "{} in {} is now {}, with the same code otherwise. The text of the memory is unchanged: check that it still reads right with the new name.",
                s(r, "old_name"), s(r, "path"), s(r, "name")
            ))
            .collect::<Vec<_>>()
    );
    // Anything else that changed keeps the memory withheld, and the draft
    // could not be approved.
    let left = memory::reasons(db, identifier, None, &data, documents, memories)?;
    if !left.is_empty() {
        return Ok(None);
    }
    Ok(Some(memory::save_scoped(
        db,
        identifier,
        p.memory_scope(),
        None,
        None,
        s(current, "kind"),
        s(current, "title"),
        s(current, "body"),
        "draft",
        &data,
    )?))
}

impl Store {
    /// `learning.relink` (propose): drafts for the reviewed memories (or the
    /// one `memory_id` names) that are withheld only because a symbol they
    /// cite was clearly renamed. A memory that has such a draft already gets
    /// no second one. No model, and nothing is approved here.
    pub fn relink_memories(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace, token, "propose", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            symbols::ensure_current(db, s(&repository, "id"))?;
            let documents = memory::documents(db, &repository, p)?;
            let memories =
                memory::list_of_scoped(db, &repository, &documents, false, p.memory_scope())?;
            let wanted = args["memory_id"].as_str();
            if let Some(id) = wanted
                && !memories
                    .iter()
                    .any(|m| s(m, "id") == id && m["state"] == "reviewed")
            {
                return Err(Error::bad("Memory unavailable"));
            }
            let waiting: Vec<&Value> = memories
                .iter()
                .filter(|m| m["state"] == "draft" && m["data"]["renamed_symbols"].is_array())
                .filter(|m| m["stale"] != true)
                .collect();
            let (mut drafts, mut unclear) = (Vec::new(), Vec::new());
            for current in memories.iter().filter(|m| {
                m["state"] == "reviewed"
                    && wanted.is_none_or(|id| s(m, "id") == id)
                    && m["stale_reasons"].as_array().is_some_and(|reasons| {
                        reasons
                            .iter()
                            .any(|r| r.as_str().is_some_and(|r| r.starts_with("symbol_missing:")))
                    })
            }) {
                if let Some(draft) = waiting
                    .iter()
                    .find(|d| d["data"]["refresh_target"]["id"] == current["id"])
                {
                    drafts.push(
                        json!({"id":draft["id"],"memory_id":current["id"],"replayed":true,
                        "renamed_symbols":draft["data"]["renamed_symbols"]}),
                    );
                    continue;
                }
                match draft(db, &repository, p, current, &documents, &memories)? {
                    Some(draft) => drafts.push(json!({"id":draft["id"],"memory_id":current["id"],
                        "revision":draft["revision"],"title":draft["title"],
                        "renamed_symbols":draft["data"]["renamed_symbols"]})),
                    None => {
                        unclear.push(json!({"memory_id":current["id"],"title":current["title"]}))
                    }
                }
            }
            Ok(
                json!({"drafts":drafts,"no_clear_rename":unclear,"approval_required":true,
                "review":"learning.review"}),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_words_are_renamed() {
        assert_eq!(
            renamed(
                "def load(x):\n    return load(x) + reload(x) + load_all",
                "load",
                "fetch"
            ),
            "def fetch(x):\n    return fetch(x) + reload(x) + load_all"
        );
        assert_eq!(renamed("éload load", "load", "x1y"), "éload x1y");
        assert_eq!(tail("Store.load"), "load");
        assert_eq!(tail("store::load"), "load");
        assert_eq!(tail("load"), "load");
    }
}
