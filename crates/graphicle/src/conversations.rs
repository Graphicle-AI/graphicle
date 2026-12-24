//! Conversations a caller stores and deletes in a project
//! (`conversation.store`, `conversation.delete`): what the MCP tools
//! `store_conversation` and `delete_conversation` run.
//!
//! One conversation is one document of the project's JSONL source
//! [`CONNECTOR_NAME`], rendered as the SDKs' `Memory.add` renders a session: a
//! `Conversation date:` line when a date is given, then `role: text` turns
//! separated by blank lines. The text passes the capture policy first
//! (private spans dropped, credentials masked), as captured sessions do. The
//! source is private to the workspace owner until its sharing is changed, and
//! what it holds is a source that recall can quote, not a reviewed memory.
//!
//! `conversation.delete` reaches this source only: it cannot delete a
//! captured session, a file or another source's document.
use crate::capture::{Applied, clean};
use crate::db::params;
use crate::store::{Store, decode, one, repo, rows, s};
use crate::{Error, Result, string};
use axum::http::StatusCode;
use graphicle_memory::standing;
use serde_json::{Value, json};

/// The source that holds a project's stored conversations.
pub const CONNECTOR_NAME: &str = "stored conversations";
/// Most messages one call stores.
pub const MAX_MESSAGES: usize = 1000;
/// Reads and writes of one conversation before a concurrent writer is reported.
const ATTEMPTS: usize = 5;

/// One line of caller text, cleaned, without line breaks or outer space.
fn label(value: &Value, what: &str, max: usize, applied: &mut Applied) -> Result<String> {
    let text = value
        .as_str()
        .filter(|text| text.len() <= max && !text.contains(['\n', '\r', '\0']))
        .ok_or_else(|| Error::bad(format!("{what} is one line of at most {max} bytes")))?;
    Ok(clean(text, applied).trim().to_string())
}

/// The turns of `messages`, each `role: text` or `role (name): text` and a
/// blank line; a message left empty by the policy is dropped.
fn turns(messages: &Value, applied: &mut Applied) -> Result<String> {
    let messages = messages
        .as_array()
        .filter(|list| (1..=MAX_MESSAGES).contains(&list.len()))
        .ok_or_else(|| Error::bad(format!("messages must list 1–{MAX_MESSAGES} messages")))?;
    let mut text = String::new();
    for message in messages {
        let role = label(&message["role"], "A message's role", 60, applied)?;
        if role.is_empty() {
            return Err(Error::bad("Each message needs a role"));
        }
        let name = match &message["name"] {
            Value::Null => String::new(),
            name => label(name, "A message's name", 200, applied)?,
        };
        let content = message["content"]
            .as_str()
            .ok_or_else(|| Error::bad("Each message needs text content"))?;
        let content = clean(content, applied);
        if content.trim().is_empty() {
            continue;
        }
        let content = if standing::is_user(&role) {
            content.into()
        } else {
            standing::quoted(&content).into_owned()
        };
        let speaker = if name.is_empty() {
            role
        } else {
            format!("{role} ({name})")
        };
        text.push_str(&format!("{speaker}: {content}\n\n"));
    }
    Ok(text)
}

/// The conversation a caller names: its id, or the source id that recall
/// cites it by (`connector:<source>:<id>`), whose source must be its own.
fn named(args: &Value) -> Result<(&str, Option<&str>)> {
    let id = string(args, "conversation_id", 300)?;
    Ok(id
        .strip_prefix("connector:")
        .and_then(|rest| rest.split_once(':'))
        .map_or((id, None), |(source, id)| (id, Some(source))))
}

/// `text` continued by `turns`, with the blank line that separates turns.
fn continued(text: &str, turns: &str) -> String {
    let gap = if text.is_empty() || text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{text}{gap}{turns}")
}

fn unknown() -> Error {
    Error::bad(
        "No conversation that store_conversation stored has this id, or it was deleted; other sources and captured sessions cannot be changed here",
    )
}

impl Store {
    /// The stored conversation `id`: its source, text, hash and metadata.
    fn stored_conversation(
        &self,
        workspace: &str,
        token: &str,
        repository: &str,
        id: &str,
    ) -> Result<Option<Value>> {
        self.authorized_read(workspace, token, "admin", |db, p| {
            let repository = repo(db, p, repository)?;
            let mut found = one(
                db,
                "SELECT d.connector_id,d.content,d.sha256,d.metadata FROM am_connector_docs d JOIN am_connectors c ON c.id=d.connector_id WHERE c.repository_id=? AND c.kind='jsonl' AND c.name=? AND d.id=? AND d.present=1 ORDER BY c.created_at,c.id LIMIT 1",
                params![s(&repository, "id"), CONNECTOR_NAME, id],
            )?;
            if let Some(found) = &mut found {
                decode(found, "metadata")?;
            }
            Ok(found)
        })
    }

    /// `conversation.store`: store `messages` as a new conversation, or add
    /// them to the end of the one `conversation_id` names. The same messages
    /// and date again are the same conversation (`event` is `unchanged`).
    pub fn conversation_store(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let repository = string(args, "repository_id", 100)?;
        let mut applied = Applied::default();
        let turns = turns(&args["messages"], &mut applied)?;
        if turns.is_empty() {
            return Err(Error::bad(
                "Every message was empty or private; nothing was stored",
            ));
        }
        let date = match &args["date"] {
            Value::Null => None,
            date => Some(label(date, "date", 100, &mut applied)?).filter(|date| !date.is_empty()),
        };
        let policy = json!({"private_spans_dropped":applied.private_spans,"credentials_redacted":applied.credentials});
        if !args["conversation_id"].is_null() {
            if !args["date"].is_null() {
                return Err(Error::bad(
                    "A stored conversation keeps its date; leave date out to add to it",
                ));
            }
            let (id, source) = named(args)?;
            let mut attempt = 0;
            loop {
                attempt += 1;
                let stored = self
                    .stored_conversation(workspace, token, repository, id)?
                    .filter(|found| source.is_none_or(|source| found["connector_id"] == source))
                    .ok_or_else(unknown)?;
                let metadata = &stored["metadata"];
                let content = continued(s(&stored, "content"), &turns);
                let document = json!({"id":id,"title":metadata["title"],"content":content,
                    "source_timestamp":metadata["source_timestamp"],"metadata":metadata["provider_metadata"],
                    "expected_sha256":stored["sha256"]});
                let connector = s(&stored, "connector_id");
                match self.import_documents(
                    workspace,
                    token,
                    &json!({"repository_id":repository,"connector_id":connector,"documents":[document]}),
                ) {
                    // Another call added to it meanwhile: add to its text.
                    Err(error) if error.status == StatusCode::CONFLICT && attempt < ATTEMPTS => {}
                    Err(error) => return Err(error),
                    Ok(imported) if imported["forgotten_skipped"] != 0 => return Err(unknown()),
                    Ok(_) => {
                        return Ok(
                            json!({"conversation_id":id,"source_id":format!("connector:{connector}:{id}"),
                            "event":"added","bytes":content.len(),"policy":policy}),
                        );
                    }
                }
            }
        }
        let content = date.as_ref().map_or_else(
            || turns.clone(),
            |date| format!("Conversation date: {date}\n\n{turns}"),
        );
        let id = graphicle_memory::text::sha256(content.as_bytes())[..32].to_string();
        if let Some(stored) = self.stored_conversation(workspace, token, repository, &id)? {
            // Also when it has grown since: its later turns stay.
            return Ok(
                json!({"conversation_id":id,"source_id":format!("connector:{}:{id}", s(&stored, "connector_id")),
                "event":"unchanged","bytes":s(&stored, "content").len(),"policy":policy}),
            );
        }
        let connector = self.connector_add(
            workspace,
            token,
            &json!({"repository_id":repository,"kind":"jsonl","name":CONNECTOR_NAME,"reuse":true,
                "config":{"acl":{"workspace_readers":false,"credentials":[]}}}),
        )?;
        let connector = s(&connector, "id");
        let stamp = date
            .as_deref()
            .filter(|date| graphicle_memory::temporal::instant(date).is_ok());
        let title = date.as_ref().map_or_else(
            || "Conversation".to_string(),
            |date| format!("Conversation {date}"),
        );
        let imported = self.import_documents(
            workspace,
            token,
            &json!({"repository_id":repository,"connector_id":connector,"documents":[{"id":id,"title":title,
                "content":content,"source_timestamp":stamp,"metadata":{"schema":"graphicle.conversation.v1"}}]}),
        )?;
        if imported["forgotten_skipped"] != 0 {
            return Ok(
                json!({"conversation_id":null,"event":"forgotten","policy":policy,
                "text":"This conversation was deleted before and stays deleted; nothing was stored"}),
            );
        }
        Ok(
            json!({"conversation_id":id,"source_id":format!("connector:{connector}:{id}"),"event":"stored",
            "bytes":content.len(),"policy":policy}),
        )
    }

    /// `conversation.delete`: certified forgetting (`source.forget`) of one
    /// conversation that `conversation.store` stored.
    pub fn conversation_delete(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let repository = string(args, "repository_id", 100)?;
        let (id, source) = named(args)?;
        let mut connectors = self.authorized_read(workspace, token, "admin", |db, p| {
            let repository = repo(db, p, repository)?;
            rows(
                db,
                "SELECT c.id FROM am_connectors c JOIN am_connector_docs d ON d.connector_id=c.id WHERE c.repository_id=? AND c.kind='jsonl' AND c.name=? AND d.id=? ORDER BY c.created_at,c.id",
                params![s(&repository, "id"), CONNECTOR_NAME, id],
            )
        })?;
        connectors.retain(|found| source.is_none_or(|source| found["id"] == source));
        if connectors.is_empty() {
            return Err(unknown());
        }
        let mut receipts = Vec::new();
        for connector in &connectors {
            let forgotten = self.maintain(
                workspace,
                token,
                "source.forget",
                &json!({"repository_id":repository,"connector_id":connector["id"],"document_ids":[id]}),
            )?;
            let receipt = &forgotten["receipt"];
            receipts
                .push(json!({"id":receipt["id"],"verified_local":receipt["verified_local"],"not_covered":receipt["not_covered"]}));
        }
        Ok(json!({"deleted":true,"conversation_id":id,"receipts":receipts}))
    }
}
