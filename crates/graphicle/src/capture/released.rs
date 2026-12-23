//! The turn rules of the releases up to 0.1.28, frozen.
//!
//! Those releases named a captured turn by its number
//! (`claude-code:<session>:0001`), counted by the rules below. They run
//! beside the current ones so that a stored turn can be told from its number
//! and its text: to give it its lasting id ([`super::upgrade`]), to keep a
//! turn forgotten under its old id forgotten, and to go on numbering turns
//! whose client gives no id. Never change what counts as a prompt here.
use super::{Kind, claude_kind, claude_prompt, codex_helper_prompt, protocol_payload};
use super::{block_text, without_reminders};
use serde_json::Value;

/// One turn as those releases counted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasedTurn {
    /// Line of its prompt in the transcript, from 0.
    pub line: usize,
    pub started_at: Option<String>,
    /// The prompt as the client wrote it, not cleaned.
    pub prompt: String,
    /// What the row is by the current rules.
    pub kind: Kind,
    /// Lines of the conversation's own rows that were taken into the turn,
    /// without the prompt's.
    pub rows: Vec<usize>,
}

/// Counts turns as the releases did, one record at a time.
#[derive(Default)]
pub(super) struct Rules {
    pub turns: Vec<ReleasedTurn>,
    helper: bool,
    messages: usize,
    events: Vec<(usize, bool, String, Option<String>)>,
}

impl Rules {
    fn prompt(&mut self, line: usize, record: &Value, prompt: String, kind: Kind) {
        self.turns.push(ReleasedTurn {
            line,
            started_at: record["timestamp"].as_str().map(str::to_string),
            prompt,
            kind,
            rows: Vec::new(),
        });
    }

    fn row(&mut self, line: usize) {
        if let Some(turn) = self.turns.last_mut() {
            turn.rows.push(line);
        }
    }

    pub fn claude(&mut self, line: usize, record: &Value) {
        if record["isSidechain"] == true || record["isMeta"] == true {
            return;
        }
        // The role came first: a row of any type with a message counted.
        let conversation = matches!(record["type"].as_str(), Some("user" | "assistant") | None);
        match record["message"]["role"]
            .as_str()
            .or(record["type"].as_str())
            .unwrap_or("")
        {
            "user" => {
                let content = &record["message"]["content"];
                if conversation
                    && content
                        .as_array()
                        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
                {
                    self.row(line);
                }
                let prompt = claude_prompt(content);
                let shown = without_reminders(&prompt);
                if !shown.trim().is_empty() && !protocol_payload(&shown) {
                    let kind = if conversation {
                        claude_kind(record, &shown)
                    } else {
                        Kind::ApiRow
                    };
                    self.prompt(line, record, prompt, kind);
                }
            }
            "assistant" if conversation => {
                let said = record["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|block| match block["type"].as_str() {
                        Some("text") => {
                            block["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                        }
                        kind => kind == Some("tool_use"),
                    });
                if said {
                    self.row(line);
                }
            }
            _ => {}
        }
    }

    pub fn codex(&mut self, line: usize, record: &Value, helper_thread: bool) {
        const PREAMBLES: [&str; 6] = [
            "<environment_context",
            "<user_instructions",
            "<permissions",
            "<INSTRUCTIONS",
            "<skills_instructions",
            "<recommended_plugins",
        ];
        let payload = &record["payload"];
        match (
            record["type"].as_str().unwrap_or(""),
            payload["type"].as_str().unwrap_or(""),
        ) {
            ("response_item", "message") => {
                let text = block_text(&payload["content"]);
                match payload["role"].as_str() {
                    Some("user") => {
                        let shown = without_reminders(&text);
                        let trimmed = shown.trim_start();
                        if trimmed.is_empty()
                            || PREAMBLES.iter().any(|p| trimmed.starts_with(p))
                            || protocol_payload(&shown)
                        {
                            return;
                        }
                        self.messages += 1;
                        self.helper = codex_helper_prompt(trimmed);
                        if !self.helper {
                            let kind = if helper_thread {
                                Kind::Other
                            } else {
                                Kind::Person
                            };
                            self.prompt(line, record, text, kind);
                        }
                    }
                    Some("assistant")
                        if !self.helper
                            && !self.turns.is_empty()
                            && !text.trim_start().is_empty() =>
                    {
                        self.messages += 1;
                        self.row(line);
                    }
                    _ => {}
                }
            }
            (
                "response_item",
                "function_call"
                | "custom_tool_call"
                | "local_shell_call"
                | "function_call_output"
                | "custom_tool_call_output"
                | "local_shell_call_output",
            ) if !self.helper => self.row(line),
            ("event_msg", kind @ ("user_message" | "agent_message")) => {
                if let Some(message) = payload["message"].as_str() {
                    self.events.push((
                        line,
                        kind == "user_message",
                        message.to_string(),
                        record["timestamp"].as_str().map(str::to_string),
                    ));
                }
            }
            _ => {}
        }
    }

    /// The end of a Codex rollout: older ones carry the conversation only as
    /// events.
    pub fn codex_end(&mut self, helper_thread: bool) {
        let events = std::mem::take(&mut self.events);
        if self.messages > 0 {
            return;
        }
        for (line, person, message, started_at) in events {
            if !person {
                if !self.helper {
                    self.row(line);
                }
                continue;
            }
            if protocol_payload(&without_reminders(&message)) {
                continue;
            }
            self.helper = codex_helper_prompt(&message);
            if !self.helper {
                self.turns.push(ReleasedTurn {
                    line,
                    started_at,
                    prompt: message,
                    kind: if helper_thread {
                        Kind::Other
                    } else {
                        Kind::Person
                    },
                    rows: Vec::new(),
                });
            }
        }
    }
}
