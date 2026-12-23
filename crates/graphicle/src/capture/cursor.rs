//! Cursor's agent transcripts
//! (`~/.cursor/projects/<folder>/agent-transcripts/<session>/<session>.jsonl`).
//!
//! One record a line: a `role` with a message of text and tool-call blocks,
//! and a `turn_ended` record when the agent stops. Cursor writes neither
//! times, ids nor tool results there, and names the project only by the
//! folder in the path ([`slug`]). The record shapes and the folder's name
//! follow Hindsight's `transcript-cursor.ts` (MIT) and claude-mem's
//! `src/cli/adapters/cursor.ts` (Apache-2.0).
use super::{Client, Prompt, Session, Turns, protocol_payload, valid_session_id};
use super::{block_text, without_reminders};
use crate::db::params;
use crate::store::{Store, rows, s};
use crate::{Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The person's words in a user message: Cursor sends what it adds (open
/// files, rules, the time) around a `<user_query>` block.
fn query(text: &str) -> String {
    const OPEN: &str = "<user_query>";
    const CLOSE: &str = "</user_query>";
    let mut found = Vec::new();
    let mut rest = text;
    while let Some((_, after)) = rest.split_once(OPEN) {
        let (inside, after) = after.split_once(CLOSE).unwrap_or((after, ""));
        found.push(inside.trim());
        rest = after;
    }
    // A person can write about the tag: a host's block begins a line.
    let host = text.lines().any(|line| line.trim_start().starts_with(OPEN));
    match host {
        true => found.join("\n"),
        false => text.to_string(),
    }
}

/// Parse a transcript; its file names the session.
pub fn parse(text: &str, session_id: &str) -> Result<Session> {
    if !valid_session_id(session_id) {
        return Err(Error::bad("Transcript names no valid session id"));
    }
    let mut session = Session {
        session_id: session_id.to_string(),
        ..Session::default()
    };
    let mut turns = Turns::new(Client::Cursor);
    let mut read = false;
    for (line, text) in text.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let kind = record["type"].as_str();
        let message = &record["message"];
        let role = message["role"]
            .as_str()
            .or(record["role"].as_str())
            .or(kind)
            .unwrap_or("");
        let content = match message["content"].is_null() {
            true => &record["content"],
            false => &message["content"],
        };
        read |= matches!(role, "user" | "assistant" | "turn_ended" | "tool_call");
        match role {
            "user" => {
                let raw = block_text(content);
                let text = query(&raw);
                let shown = without_reminders(&text);
                if shown.trim().is_empty() || protocol_payload(&shown) {
                    continue;
                }
                turns.prompt(Prompt {
                    line,
                    started_at: record["timestamp"].as_str().map(str::to_string),
                    key: None,
                    raw: &raw,
                    text: &text,
                    origin: None,
                    command: false,
                    queued: false,
                });
            }
            "assistant" => {
                turns.row(line, false);
                match content {
                    Value::Array(blocks) => {
                        for block in blocks {
                            match block["type"].as_str() {
                                Some("text") => turns.answer(s(block, "text")),
                                // No result follows, so none is awaited.
                                Some("tool_use") => {
                                    turns.call("", "", s(block, "name"), &block["input"]);
                                }
                                _ => {}
                            }
                        }
                    }
                    content => turns.answer(content.as_str().unwrap_or("")),
                }
            }
            "tool_call" => {
                turns.row(line, false);
                turns.call("", "", s(&record, "name"), &record["args"]);
            }
            "turn_ended" => {
                if let Some(draft) = turns.current() {
                    draft.closed = true;
                }
            }
            _ => {}
        }
    }
    if !read {
        return Err(Error::bad("Not a Cursor transcript"));
    }
    turns.finish(&mut session);
    Ok(session)
}

/// How Cursor names a project's folder: letters and digits of the path, with
/// one `-` for whatever is between them.
pub fn slug(folder: &str) -> String {
    folder
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// The registered folder a transcript belongs to: the one Cursor names as the
/// transcript's path does. None when no folder, or more than one, does.
pub fn folder_of(
    store: &Store,
    session: &crate::local::Session,
    transcript: &Path,
) -> Result<Option<PathBuf>> {
    let parts: Vec<&str> = transcript.iter().filter_map(|p| p.to_str()).collect();
    let Some(at) = parts.iter().rposition(|part| *part == "agent-transcripts") else {
        return Ok(None);
    };
    let Some(name) = at.checked_sub(1).map(|at| parts[at]) else {
        return Ok(None);
    };
    let folders: Vec<String> =
        store.authorized_read(&session.workspace, &session.capability, "read", |db, p| {
            Ok(rows(
                db,
                "SELECT DISTINCT path FROM repo_folders WHERE workspace_id=? AND path IS NOT NULL ORDER BY path",
                params![p.workspace],
            )?
            .iter()
            .map(|row| s(row, "path").to_string())
            .filter(|path| slug(path) == name)
            .collect())
        })?;
    Ok(match &folders[..] {
        [folder] => Some(PathBuf::from(folder)),
        _ => None,
    })
}

/// The transcript a hook's input names: Cursor gives its path, or the
/// conversation and the workspace folder it is made from.
pub fn hook_transcript(payload: &Value) -> Option<PathBuf> {
    if let Some(path) = payload["transcript_path"].as_str() {
        return Some(PathBuf::from(path));
    }
    let id = payload["conversation_id"]
        .as_str()
        .or(payload["session_id"].as_str())
        .filter(|id| valid_session_id(id) && !id.starts_with('.'))?;
    let folder = payload["workspace_roots"][0]
        .as_str()
        .or(payload["cwd"].as_str())?;
    Some(
        super::default_root(Client::Cursor)?
            .join(slug(folder))
            .join("agent-transcripts")
            .join(id)
            .join(format!("{id}.jsonl")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_hosts_block_marks_the_persons_words() {
        assert_eq!(
            query("<open_files>\na.rs\n</open_files>\n<user_query>\nFix it\n</user_query>"),
            "Fix it"
        );
        let said = "Why does it write <user_query> around prompts?";
        assert_eq!(query(said), said);
    }

    #[test]
    fn folders_are_named_as_cursor_names_them() {
        assert_eq!(
            slug("/Users/foo.bar/work_spaces/app"),
            "Users-foo-bar-work-spaces-app"
        );
        assert_eq!(slug("c:\\Users\\me\\my app"), "c-Users-me-my-app");
    }
}
