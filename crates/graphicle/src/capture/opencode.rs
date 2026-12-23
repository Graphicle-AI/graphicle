//! OpenCode's sessions, from its database
//! (`~/.local/share/opencode/opencode.db`, SQLite, opened read-only).
//!
//! OpenCode 1 keeps a message's role in `message` and its text and tool calls
//! in `part`; OpenCode 2 keeps the text of a user's message in
//! `session_message`, and an assistant's content there or in `session_part`.
//! An upgraded database holds both, with the same message ids. Sessions with
//! a parent are sub-agents'. A forked OpenCode 2 session holds copies of its
//! parent's messages under new ids with their times. The layout follows
//! claude-mem's `src/services/prompt-import/readers.ts` (Apache-2.0).
use super::{Client, Prompt, Session, Turns, protocol_payload, valid_session_id};
use super::{block_text, without_reminders};
use crate::store::s;
use crate::{Error, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, ToSql};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Forks followed back to a message's first copy.
const MAX_FORKS: usize = 64;

fn failed(error: rusqlite::Error) -> Error {
    Error::bad(format!("OpenCode's database cannot be read: {error}"))
}

/// Which tables a database has.
struct Layout {
    db: Connection,
    first: bool,
    second: bool,
    parts: bool,
    forks: bool,
}

/// One message in time order.
struct Message {
    id: String,
    role: String,
    created: i64,
    data: Value,
    parts: Vec<Value>,
}

fn json(row: &Row<'_>, at: usize) -> rusqlite::Result<Value> {
    let text: Option<String> = row.get(at)?;
    Ok(text
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

impl Layout {
    fn open(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(failed)?;
        db.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(failed)?;
        let mut layout = Self {
            db,
            first: false,
            second: false,
            parts: false,
            forks: false,
        };
        let columns = |table: &str| {
            layout.all("SELECT name FROM pragma_table_info(?)", &[&table], |row| {
                row.get::<_, String>(0)
            })
        };
        let has = |table: &str| Ok::<_, Error>(!columns(table)?.is_empty());
        let first = has("session")? && has("message")? && has("part")?;
        let second = has("session_v2")? && has("session_message")?;
        let parts = has("session_part")?;
        let forks = columns("session_v2")?
            .iter()
            .any(|c| c == "fork_session_id");
        if !first && !second {
            return Err(Error::bad("Not an OpenCode database"));
        }
        (layout.first, layout.second, layout.parts, layout.forks) = (first, second, parts, forks);
        Ok(layout)
    }

    fn all<T>(
        &self,
        sql: &str,
        values: &[&dyn ToSql],
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.db.prepare(sql).map_err(failed)?;
        let found = statement.query_map(values, read).map_err(failed)?;
        found.collect::<rusqlite::Result<_>>().map_err(failed)
    }

    /// The session tables, the older first.
    fn tables(&self) -> impl Iterator<Item = &'static str> {
        [(self.first, "session"), (self.second, "session_v2")]
            .into_iter()
            .filter_map(|(has, table)| has.then_some(table))
    }

    /// The session `session` was forked from, and when.
    fn fork(&self, session: &str) -> Result<Option<(String, i64)>> {
        if !self.forks {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT fork_session_id,time_created FROM session_v2 WHERE id=?",
                [session],
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(failed)?
            .and_then(|(from, at)| from.map(|from| (from, at))))
    }

    /// The id a copied message had where it was typed: the message of the
    /// parent with its time and text, through any chain of forks.
    fn typed_as(&self, session: &str, message: &Message) -> Result<String> {
        let (mut session, mut id) = (session.to_string(), message.id.clone());
        for _ in 0..MAX_FORKS {
            let Some((parent, _)) = self
                .fork(&session)?
                .filter(|(_, forked)| message.created < *forked)
            else {
                break;
            };
            let same = self
                .all(
                    "SELECT id,data FROM session_message WHERE session_id=? AND time_created=? AND type='user' ORDER BY id",
                    &[&parent, &message.created],
                    |row| Ok((row.get::<_, String>(0)?, json(row, 1)?)),
                )?
                .into_iter()
                .find(|(_, data)| data["text"] == message.data["text"]);
            let Some((parents, _)) = same else {
                break;
            };
            (session, id) = (parent, parents);
        }
        Ok(id)
    }

    fn messages(&self, session: &str) -> Result<Vec<Message>> {
        let mut messages = Vec::new();
        let mut current: BTreeSet<String> = BTreeSet::new();
        if self.second {
            messages = self.all(
                "SELECT id,type,time_created,data FROM session_message WHERE session_id=?",
                &[&session],
                |row| {
                    Ok(Message {
                        id: row.get(0)?,
                        role: row.get(1)?,
                        created: row.get(2)?,
                        data: json(row, 3)?,
                        parts: Vec::new(),
                    })
                },
            )?;
            let mut split: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            if self.parts {
                for (message, data) in self.all(
                    "SELECT p.message_id,p.data FROM session_part p JOIN session_message m ON m.id=p.message_id WHERE m.session_id=? ORDER BY p.message_id,p.ordinal",
                    &[&session],
                    |row| Ok((row.get::<_, String>(0)?, json(row, 1)?)),
                )? {
                    split.entry(message).or_default().push(data);
                }
            }
            for message in &mut messages {
                message.parts = split.remove(&message.id).unwrap_or_default();
                if let Some(inline) = message.data["content"].as_array() {
                    message.parts.extend(inline.iter().cloned());
                }
                current.insert(message.id.clone());
            }
        }
        if self.first {
            let mut parts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for (message, data) in self.all(
                "SELECT message_id,data FROM part WHERE session_id=? ORDER BY message_id,id",
                &[&session],
                |row| Ok((row.get::<_, String>(0)?, json(row, 1)?)),
            )? {
                parts.entry(message).or_default().push(data);
            }
            for (id, created, data) in self.all(
                "SELECT id,time_created,data FROM message WHERE session_id=?",
                &[&session],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, json(row, 2)?)),
            )? {
                if !current.contains(&id) {
                    messages.push(Message {
                        role: s(&data, "role").to_string(),
                        parts: parts.remove(&id).unwrap_or_default(),
                        id,
                        created,
                        data,
                    });
                }
            }
        }
        messages.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
        Ok(messages)
    }
}

/// The people's sessions of a database, the latest changed first.
pub fn sessions(path: &Path, since: Option<i64>, limit: usize) -> Result<Vec<String>> {
    let layout = Layout::open(path)?;
    let mut changed: BTreeMap<String, i64> = BTreeMap::new();
    for table in layout.tables() {
        let updated = layout
            .all(
                "SELECT name FROM pragma_table_info(?) WHERE name='time_updated'",
                &[&table],
                |row| row.get::<_, String>(0),
            )?
            .pop()
            .unwrap_or_else(|| "time_created".into());
        for (id, at) in layout.all(
            &format!("SELECT id,{updated} FROM {table} WHERE parent_id IS NULL"),
            &[],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )? {
            let known = changed.entry(id).or_insert(at);
            *known = at.max(*known);
        }
    }
    let mut found: Vec<(i64, String)> = changed
        .into_iter()
        .filter(|(id, at)| valid_session_id(id) && since.is_none_or(|since| *at >= since))
        .map(|(id, at)| (at, id))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.truncate(limit);
    Ok(found.into_iter().map(|(_, id)| id).collect())
}

/// Read one session.
pub fn read(path: &Path, session_id: &str) -> Result<Session> {
    if !valid_session_id(session_id) {
        return Err(Error::bad("Invalid session id"));
    }
    let layout = Layout::open(path)?;
    let mut session = Session {
        session_id: session_id.to_string(),
        ..Session::default()
    };
    for table in layout.tables() {
        let folder: Option<Option<String>> = layout
            .db
            .query_row(
                &format!("SELECT directory FROM {table} WHERE id=?"),
                [session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        if let Some(folder) = folder.flatten().filter(|folder| !folder.is_empty()) {
            session.cwd = Some(folder);
        }
    }
    let fork = layout.fork(session_id)?;
    let mut turns = Turns::new(Client::OpenCode);
    for (line, message) in layout.messages(session_id)?.iter().enumerate() {
        let origin = fork
            .as_ref()
            .filter(|(parent, at)| message.created < *at && valid_session_id(parent))
            .map(|(parent, _)| parent.clone());
        match message.role.as_str() {
            "user" => {
                let text = match message.data["text"].as_str() {
                    Some(text) => text.to_string(),
                    None => message
                        .parts
                        .iter()
                        .filter(|part| {
                            part["type"] == "text"
                                && part["synthetic"] != true
                                && part["ignored"] != true
                        })
                        .map(|part| s(part, "text"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                };
                let shown = without_reminders(&text);
                if shown.trim().is_empty() || protocol_payload(&shown) {
                    continue;
                }
                let key = match origin.is_some() {
                    true => layout.typed_as(session_id, message)?,
                    false => message.id.clone(),
                };
                turns.prompt(Prompt {
                    line,
                    started_at: chrono::DateTime::from_timestamp_millis(message.created)
                        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
                    key: Some(&key),
                    raw: &text,
                    text: &text,
                    origin,
                    command: false,
                    queued: false,
                });
            }
            // The summary after a compaction is the client's.
            "assistant" if message.data["summary"] != true => {
                turns.row(line, origin.is_some());
                for part in &message.parts {
                    match part["type"].as_str() {
                        Some("text") => turns.answer(s(part, "text")),
                        Some("tool") => tool(&mut turns, part),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    turns.finish(&mut session);
    Ok(session)
}

/// A tool call with, once it ended, its reply.
fn tool(turns: &mut Turns, part: &Value) {
    let id = part["callID"]
        .as_str()
        .or(part["id"].as_str())
        .unwrap_or("");
    let name = part["tool"].as_str().or(part["name"].as_str());
    let state = &part["state"];
    turns.call(id, "", name.unwrap_or("tool"), &state["input"]);
    let (marker, reply) = match state["status"].as_str() {
        Some("completed") => {
            let output = ["output", "content"]
                .iter()
                .map(|key| &state[*key])
                .find(|value| !value.is_null());
            ("", output)
        }
        Some("error") => (" (error)", Some(&state["error"])),
        _ => return,
    };
    let exit = state["metadata"]["exit"].as_i64();
    turns.result(id, marker, &block_text(reply.unwrap_or(&Value::Null)), exit);
}
