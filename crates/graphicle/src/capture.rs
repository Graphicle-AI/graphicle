//! Agent-session capture: completed turns of Claude Code, Codex and Muse
//! Code transcripts become documents of a per-project "agent sessions" JSONL
//! connector through the ordinary delta import — originals that can be
//! searched, cited and forgotten like any other source, never summaries.
//!
//! The capture policy is explicit and recorded on every document:
//! * `<private>…</private>` spans (and client-injected `<system-reminder>`
//!   blocks) are dropped before anything else sees the text;
//! * credentials are masked where they match known shapes (keyed values, URL
//!   userinfo, presigned-URL parameters, token formats, long base64 runs and
//!   the code graph's shape rule; [`redaction`]): risk reduction, not a
//!   guarantee. The metadata fields (`cwd`, `git_branch`, `files_touched`) go
//!   through the same cleaning, and turns stored by an earlier build are
//!   cleaned again when the store is opened ([`redact_stored`]);
//! * tool inputs and outputs over [`TOOL_TEXT_CAP`] bytes become
//!   `[tool output: N bytes, sha256 …]`;
//! * everything else is stored verbatim.
//!
//! A turn is one user prompt with everything that answered it; the prompts of
//! Codex's own helper threads (naming a task, consolidating its memories,
//! suggesting what to try) are not a person's and start no turn. Only completed
//! turns are imported, each once (`<client>:<session>:<turn>`); a forgotten
//! turn is never re-imported (the connector's tombstones). `session.forget`
//! forgets a whole session with a receipt and blocks its later turns. Hooks
//! never block the agent: they read the transcript path the client passes and
//! hand the import to a detached process, and they always exit 0. No model is
//! called.
//!
//! The connector is created on first capture and is private to the workspace
//! owner (`workspace_readers: false`); `connector.sharing` can widen it.
//! Pausing it (`connector.state`) stops capture. Deleting it forgets every
//! captured turn, but transcripts still on disk are captured again while the
//! hooks stay installed — `session.forget` is the lasting way to forget.
use crate::db::{Connection, params};
use crate::{
    Error, Result, id, now,
    store::{Store, one, repo, rows, s},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod backup;
mod redaction;
pub use redaction::{CREDENTIALS_POLICY, REDACTION_RULES, redact_stored, redaction_pending};

/// Name of the per-project connector captured sessions live in.
pub const CONNECTOR_NAME: &str = "agent sessions";
/// Tool inputs and outputs longer than this are stored as a size and digest.
pub const TOOL_TEXT_CAP: usize = 16 * 1024;
/// Largest rendered turn, kept under the default connector document text
/// limit of earlier builds (512 KiB) so turns render as they always have;
/// the limit itself is `limits.document_text_bytes` (default 8 MiB).
const TURN_CAP: usize = 480 * 1024;
/// Session-start context budget, in characters.
pub const START_CONTEXT_CHARS: usize = 8000;

/// The coding client a transcript comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    ClaudeCode,
    Codex,
    Muse,
}

impl Client {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "claude-code" | "claude_code" | "claude" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "muse" | "muse-code" => Ok(Self::Muse),
            _ => Err(Error::bad("Choose the claude-code, codex or muse client")),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Muse => "muse",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Muse => "Muse Code",
        }
    }
}

/// What the capture policy did to one turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub private_spans: usize,
    pub credentials: usize,
    pub elided: usize,
}

/// One completed turn, rendered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub index: usize,
    pub started_at: Option<String>,
    pub prompt: String,
    pub text: String,
    pub tools: Vec<String>,
    pub files: BTreeSet<String>,
    pub exit_codes: Vec<i64>,
    pub applied: Applied,
}

/// A parsed transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub session_id: String,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    /// Completed turns only.
    pub turns: Vec<Turn>,
    /// Turns seen, including an unfinished last one.
    pub seen: usize,
}

#[derive(Default)]
struct Draft {
    started_at: Option<String>,
    prompt: String,
    parts: Vec<String>,
    tools: Vec<String>,
    files: BTreeSet<String>,
    exit_codes: Vec<i64>,
    applied: Applied,
    answered: bool,
    open_calls: BTreeSet<String>,
}

/// The tags whose spans are dropped: `<private>` (index 0) and
/// `<system-reminder>` (index 1).
const HIDDEN_TAGS: [&str; 2] = ["private", "system-reminder"];

/// The hidden tag at byte `at` of `lower` (ASCII-lowercased text), if any:
/// whether it closes, which tag ([`HIDDEN_TAGS`]) and where it ends. The
/// name must end there, at `>`, `/`, whitespace or the end of the text
/// (`<private>`, `<private class="x">`, not `<PrivateKey>`, `<private-key>`
/// or the string `"<private"` in code); a closing tag is `</name>` with
/// optional space. An opening tag never runs past the next `<`: a
/// `<private` whose `>` is missing there still opens a span (it ends at
/// that `<`, or the end of the text), a `<system-reminder` without one is
/// no tag.
fn hidden_tag(lower: &str, at: usize) -> Option<(bool, usize, usize)> {
    let rest = &lower[at..];
    let (closing, rest) = match rest.strip_prefix("</") {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix('<')?),
    };
    for (kind, name) in HIDDEN_TAGS.iter().enumerate() {
        let Some(after) = rest.strip_prefix(name) else {
            continue;
        };
        let from = lower.len() - after.len();
        if closing {
            let trimmed = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
            return trimmed.starts_with('>').then_some((
                true,
                kind,
                lower.len() - trimmed.len() + 1,
            ));
        }
        if !after
            .bytes()
            .next()
            .is_none_or(|b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
        {
            continue;
        }
        let limit = after.find('<').unwrap_or(after.len());
        return match after[..limit].find('>') {
            Some(end) => Some((false, kind, from + end + 1)),
            None if kind == 0 => Some((false, kind, from + limit)),
            None => None,
        };
    }
    None
}

/// The hidden tags of `lower`, in order: (start, closing, kind, end).
fn hidden_tags(lower: &str) -> Vec<(usize, bool, usize, usize)> {
    let mut tags = Vec::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find('<') {
        let start = at + found;
        match hidden_tag(lower, start) {
            Some((closing, kind, end)) => {
                tags.push((start, closing, kind, end));
                at = end.max(start + 1);
            }
            None => at = start + 1,
        }
    }
    tags
}

/// Remove hidden spans: `<private>` spans (unless `reminders_only`) and
/// client-injected `<system-reminder>` blocks. Spans of each tag nest, and
/// each opening tag is paired with its own closing tag as brackets are; an
/// unclosed `<private>` hides everything after it, an unclosed
/// `<system-reminder>` is left as it is. A `<system-reminder>` block that
/// holds the opening of a `<private>` span hides through the end of that
/// span. One pass over the tags: linear in the text.
fn strip_hidden(text: &str, applied: &mut Applied, reminders_only: bool) -> String {
    // ASCII lowercasing keeps every byte offset, and every offset used is
    // at an ASCII `<` or `>` or the end.
    let lower = text.to_ascii_lowercase();
    let tags = hidden_tags(&lower);
    // The end of the closing tag paired with each opening tag, if any.
    let mut pair: Vec<Option<usize>> = vec![None; tags.len()];
    let mut open: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
    for (index, &(_, closing, kind, end)) in tags.iter().enumerate() {
        if !closing {
            open[kind].push(index);
        } else if let Some(opened) = open[kind].pop() {
            pair[opened] = Some(end);
        }
    }
    // Where each `<private>` span ends (the end of the text when unclosed),
    // in order of its opening tag.
    let private: Vec<(usize, usize)> = tags
        .iter()
        .zip(&pair)
        .filter(|((_, closing, kind, _), _)| !closing && *kind == 0)
        .map(|((start, ..), end)| (*start, end.unwrap_or(text.len())))
        .collect();
    let mut next_private = 0;
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (index, &(start, closing, kind, _)) in tags.iter().enumerate() {
        if closing || start < last || (kind == 0 && reminders_only) {
            continue;
        }
        let mut end = match (kind, pair[index]) {
            (_, Some(end)) => end,
            (0, None) => text.len(),
            _ => continue,
        };
        if kind == 1 {
            // A `<private>` span opened inside the block ends it no sooner.
            while let Some(&(at, until)) = private.get(next_private)
                && at < end
            {
                if at >= start {
                    end = end.max(until);
                }
                next_private += 1;
            }
        }
        out.push_str(&text[last..start]);
        applied.private_spans += 1;
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Remove `<private>` spans and client-injected `<system-reminder>` blocks.
fn strip_private(text: &str, applied: &mut Applied) -> String {
    strip_hidden(text, applied, false)
}

/// A prompt as a person wrote it, for deciding whether it is one: without
/// client-injected `<system-reminder>` blocks (a message holding only those
/// is no prompt). `<private>` spans stay: a private prompt is still a turn.
fn without_reminders(text: &str) -> String {
    strip_hidden(text, &mut Applied::default(), true)
}

/// Mask credential-shaped text ([`redaction`]) and count what was masked.
fn redact(text: &str, applied: &mut Applied) -> String {
    let (out, count) = redaction::redact(text);
    applied.credentials += count;
    out
}

/// Apply the capture policy to free text (prompts, answers, work-state values).
pub(crate) fn clean(text: &str, applied: &mut Applied) -> String {
    redact(&strip_private(text, applied), applied)
}

/// Apply the policy to a tool input or output: clean, then elide past the cap.
fn tool_text(kind: &str, text: &str, applied: &mut Applied) -> String {
    let text = clean(text, applied);
    if text.len() <= TOOL_TEXT_CAP {
        return text;
    }
    applied.elided += 1;
    format!(
        "[tool {kind}: {} bytes, sha256 {}]",
        text.len(),
        graphicle_memory::text::sha256(text.as_bytes())
    )
}

/// Paths a tool call names (`file_path`, `path`, `notebook_path`, patch
/// headers), outside its `<private>` spans: a path inside one is not recorded.
fn paths_of(input: &Value, files: &mut BTreeSet<String>) {
    let mut ignored = Applied::default();
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(path) = input[key]
            .as_str()
            .filter(|p| !p.is_empty() && p.len() <= 1000)
        {
            let path = strip_private(path, &mut ignored);
            if !path.trim().is_empty() {
                files.insert(path);
            }
        }
    }
    let text = match input {
        Value::String(text) => text.as_str(),
        _ => input["input"]
            .as_str()
            .or(input["patch"].as_str())
            .unwrap_or(""),
    };
    let text = strip_private(text, &mut ignored);
    for line in text.lines() {
        for marker in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
            if let Some(path) = line
                .strip_prefix(marker)
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                files.insert(path.to_string());
            }
        }
    }
}

fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.clone()),
                _ => part["text"].as_str().map(str::to_string),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn compact(input: &Value) -> String {
    match input {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn finish(draft: Draft, index: usize) -> Turn {
    let mut text = draft.parts.join("\n");
    if text.len() > TURN_CAP {
        let mut cut = TURN_CAP;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n[turn truncated at 480 KiB]");
    }
    Turn {
        index,
        started_at: draft.started_at,
        prompt: draft.prompt,
        text,
        tools: draft.tools,
        files: draft.files,
        exit_codes: draft.exit_codes,
        applied: draft.applied,
    }
}

/// Collect turns: `drafts` in order; all but the last are complete, the last
/// when it was answered and every tool call it made returned.
fn close(drafts: Vec<Draft>, session: &mut Session) {
    session.seen = drafts.len();
    let total = drafts.len();
    for (position, draft) in drafts.into_iter().enumerate() {
        let last = position + 1 == total;
        if last && (!draft.answered || !draft.open_calls.is_empty()) {
            break;
        }
        session.turns.push(finish(draft, position + 1));
    }
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parse a Claude Code transcript (`~/.claude/projects/<dir>/<session>.jsonl`).
/// Sidechain (sub-agent) and meta records are skipped, a protocol notice
/// ([`protocol_payload`]) does not start a turn, and thinking blocks are
/// never stored.
pub fn parse_claude_code(text: &str) -> Result<Session> {
    let mut session = Session::default();
    let mut drafts: Vec<Draft> = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(id) = record["sessionId"].as_str()
            && session.session_id.is_empty()
        {
            session.session_id = id.to_string();
        }
        if let Some(cwd) = record["cwd"].as_str().filter(|c| !c.is_empty()) {
            session.cwd = Some(cwd.to_string());
        }
        if let Some(branch) = record["gitBranch"].as_str().filter(|b| !b.is_empty()) {
            session.branch = Some(branch.to_string());
        }
        if record["isSidechain"] == true || record["isMeta"] == true {
            continue;
        }
        let message = &record["message"];
        let role = message["role"]
            .as_str()
            .or(record["type"].as_str())
            .unwrap_or("");
        let stamp = record["timestamp"].as_str().map(str::to_string);
        match role {
            "user" => {
                let content = &message["content"];
                let mut prompt = Vec::new();
                let mut results = Vec::new();
                match content {
                    Value::String(text) => prompt.push(text.clone()),
                    Value::Array(blocks) => {
                        for block in blocks {
                            match block["type"].as_str() {
                                Some("tool_result") => results.push(block),
                                Some("text") => {
                                    prompt.push(block["text"].as_str().unwrap_or("").to_string())
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(draft) = drafts.last_mut() {
                    for result in results {
                        let id = s(result, "tool_use_id").to_string();
                        draft.open_calls.remove(&id);
                        let name = names.get(&id).cloned().unwrap_or_else(|| "tool".into());
                        let output = block_text(&result["content"]);
                        let marker = if result["is_error"] == true {
                            " (error)"
                        } else {
                            ""
                        };
                        let body = tool_text("output", &output, &mut draft.applied);
                        draft
                            .parts
                            .push(format!("tool {name} output{marker}: {body}"));
                    }
                }
                let prompt = prompt.join("\n");
                let shown = without_reminders(&prompt);
                if !shown.trim().is_empty() && !protocol_payload(&shown) {
                    let mut draft = Draft {
                        started_at: stamp,
                        ..Draft::default()
                    };
                    let cleaned = clean(&prompt, &mut draft.applied);
                    draft.prompt = cleaned.trim().to_string();
                    draft.parts.push(format!("user: {}", cleaned.trim()));
                    drafts.push(draft);
                }
            }
            "assistant" => {
                let Some(draft) = drafts.last_mut() else {
                    continue;
                };
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text =
                                clean(block["text"].as_str().unwrap_or(""), &mut draft.applied);
                            if !text.trim().is_empty() {
                                draft.parts.push(format!("assistant: {}", text.trim()));
                                draft.answered = true;
                            }
                        }
                        Some("tool_use") => {
                            let name = clean(s(block, "name"), &mut draft.applied);
                            let id = s(block, "id").to_string();
                            paths_of(&block["input"], &mut draft.files);
                            let input =
                                tool_text("input", &compact(&block["input"]), &mut draft.applied);
                            draft.parts.push(format!("tool {name}: {input}"));
                            if !draft.tools.contains(&name) {
                                draft.tools.push(name.clone());
                            }
                            if !id.is_empty() {
                                names.insert(id.clone(), name);
                                draft.open_calls.insert(id);
                            }
                            draft.answered = true;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !valid_session_id(&session.session_id) {
        return Err(Error::bad("Transcript names no valid session id"));
    }
    close(drafts, &mut session);
    Ok(session)
}

/// Whether a user message is only a client's protocol notice — a single
/// `<task-notification>` block, which Claude Code sends when a background
/// task ends — rather than something a person typed (claude-mem's
/// `isInternalProtocolPayload` in `src/utils/tag-stripping.ts`). A notice
/// with anything around it, a nested notice, or a message over 256 KiB is
/// left as a prompt. Any client.
fn protocol_payload(text: &str) -> bool {
    const OPEN: &str = "<task-notification";
    const CLOSE: &str = "</task-notification";
    let boundary = |rest: &str| {
        !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if text.len() > 256 * 1024 {
        return false;
    }
    let Some(rest) = text.trim_start().strip_prefix(OPEN) else {
        return false;
    };
    if !boundary(rest) {
        return false;
    }
    let Some(end) = rest.find('>') else {
        return false;
    };
    let body = &rest[end + 1..];
    for (at, _) in body.match_indices('<') {
        let tail = &body[at..];
        if let Some(after) = tail.strip_prefix(OPEN)
            && boundary(after)
        {
            return false;
        }
        if let Some(after) = tail.strip_prefix(CLOSE)
            && boundary(after)
        {
            return after
                .strip_prefix('>')
                .is_some_and(|left| left.trim().is_empty());
        }
    }
    false
}

/// Whether a Codex user message is the prompt of one of Codex's own helper
/// threads — naming a task, consolidating memories, suggesting what to try —
/// which arrive the way a person's prompt does. Each pattern is the helper's
/// opening line, never something a person would type (claude-mem ffdff16,
/// `src/utils/tag-stripping.ts`). Codex only: from another client the same
/// text is a person's prompt.
fn codex_helper_prompt(text: &str) -> bool {
    use std::sync::OnceLock;
    static OPENINGS: OnceLock<regex::Regex> = OnceLock::new();
    OPENINGS
        .get_or_init(|| {
            regex::Regex::new(concat!(
                r"^(?:You are a helpful assistant\. You will be presented with a user prompt, ",
                r"and your job is to provide a short title",
                r"|## Memory Writing Agent: Phase 2 \(Consolidation\)",
                r"|# Overview\r?\n(?:\r?\n)?Generate 0 to 3 hyperpersonalized suggestions)",
            ))
            .unwrap()
        })
        .is_match(text.trim_start())
}

/// Parse a Codex rollout (`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`).
/// Environment, instruction, skill and plugin preambles and protocol notices
/// ([`protocol_payload`]) are not user prompts; a helper
/// thread's prompt ([`codex_helper_prompt`]) and everything answering it are
/// not captured; reasoning is never stored.
pub fn parse_codex(text: &str) -> Result<Session> {
    let mut session = Session::default();
    let mut drafts: Vec<Draft> = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut fallback: Vec<(String, String, Option<String>)> = Vec::new();
    let mut messages = 0usize;
    // Inside a helper prompt's turn: skipped up to the next user prompt.
    let mut helper = false;
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = &record["payload"];
        let stamp = record["timestamp"].as_str().map(str::to_string);
        match record["type"].as_str().unwrap_or("") {
            "session_meta" => {
                if session.session_id.is_empty()
                    && let Some(id) = payload["id"].as_str().or(payload["session_id"].as_str())
                {
                    session.session_id = id.to_string();
                }
                if let Some(cwd) = payload["cwd"].as_str() {
                    session.cwd = Some(cwd.to_string());
                }
                if let Some(branch) = payload["git"]["branch"].as_str() {
                    session.branch = Some(branch.to_string());
                }
            }
            "turn_context" => {
                if session.cwd.is_none()
                    && let Some(cwd) = payload["cwd"].as_str()
                {
                    session.cwd = Some(cwd.to_string());
                }
            }
            "response_item" => match payload["type"].as_str().unwrap_or("") {
                "message" => {
                    let role = payload["role"].as_str().unwrap_or("");
                    let text = block_text(&payload["content"]);
                    let trimmed = text.trim_start();
                    if role == "user" {
                        // Decided on the message without client-injected
                        // `<system-reminder>` blocks, as Claude Code's.
                        let shown = without_reminders(&text);
                        let trimmed = shown.trim_start();
                        if trimmed.is_empty()
                            || [
                                "<environment_context",
                                "<user_instructions",
                                "<permissions",
                                "<INSTRUCTIONS",
                                "<skills_instructions",
                                "<recommended_plugins",
                            ]
                            .iter()
                            .any(|p| trimmed.starts_with(p))
                            || protocol_payload(&shown)
                        {
                            continue;
                        }
                        messages += 1;
                        helper = codex_helper_prompt(trimmed);
                        if helper {
                            continue;
                        }
                        let mut draft = Draft {
                            started_at: stamp,
                            ..Draft::default()
                        };
                        let cleaned = clean(&text, &mut draft.applied);
                        draft.prompt = cleaned.trim().to_string();
                        draft.parts.push(format!("user: {}", cleaned.trim()));
                        drafts.push(draft);
                    } else if role == "assistant"
                        && !helper
                        && let Some(draft) = drafts.last_mut()
                        && !trimmed.is_empty()
                    {
                        messages += 1;
                        let cleaned = clean(&text, &mut draft.applied);
                        draft.parts.push(format!("assistant: {}", cleaned.trim()));
                        draft.answered = true;
                    }
                }
                "function_call" | "custom_tool_call" | "local_shell_call" => {
                    let Some(draft) = drafts.last_mut().filter(|_| !helper) else {
                        continue;
                    };
                    let name = clean(
                        payload["name"].as_str().unwrap_or("shell"),
                        &mut draft.applied,
                    );
                    let input = payload
                        .get("arguments")
                        .or(payload.get("input"))
                        .or(payload.get("action"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let parsed = input
                        .as_str()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .unwrap_or_else(|| input.clone());
                    paths_of(&parsed, &mut draft.files);
                    paths_of(&input, &mut draft.files);
                    let shown = tool_text("input", &compact(&input), &mut draft.applied);
                    draft.parts.push(format!("tool {name}: {shown}"));
                    if !draft.tools.contains(&name) {
                        draft.tools.push(name.clone());
                    }
                    if let Some(id) = payload["call_id"].as_str() {
                        names.insert(id.to_string(), name);
                        draft.open_calls.insert(id.to_string());
                    }
                    draft.answered = true;
                }
                "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                    let Some(draft) = drafts.last_mut().filter(|_| !helper) else {
                        continue;
                    };
                    let id = payload["call_id"].as_str().unwrap_or("").to_string();
                    draft.open_calls.remove(&id);
                    let name = names.get(&id).cloned().unwrap_or_else(|| "tool".into());
                    let raw = &payload["output"];
                    let structured = raw
                        .as_str()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .unwrap_or_else(|| raw.clone());
                    if let Some(code) = structured["metadata"]["exit_code"].as_i64() {
                        draft.exit_codes.push(code);
                    }
                    let output = match structured.get("output") {
                        Some(Value::String(text)) => text.clone(),
                        _ => block_text(raw),
                    };
                    let body = tool_text("output", &output, &mut draft.applied);
                    draft.parts.push(format!("tool {name} output: {body}"));
                }
                _ => {}
            },
            "event_msg" => {
                let kind = payload["type"].as_str().unwrap_or("");
                if let Some(message) = payload["message"].as_str()
                    && (kind == "user_message" || kind == "agent_message")
                {
                    fallback.push((kind.to_string(), message.to_string(), stamp));
                }
            }
            _ => {}
        }
    }
    // Older rollouts carry the conversation only as events.
    if messages == 0 {
        for (kind, message, stamp) in fallback {
            if kind == "user_message" {
                if protocol_payload(&without_reminders(&message)) {
                    continue;
                }
                helper = codex_helper_prompt(&message);
                if helper {
                    continue;
                }
                let mut draft = Draft {
                    started_at: stamp,
                    ..Draft::default()
                };
                let cleaned = clean(&message, &mut draft.applied);
                draft.prompt = cleaned.trim().to_string();
                draft.parts.push(format!("user: {}", cleaned.trim()));
                drafts.push(draft);
            } else if !helper && let Some(draft) = drafts.last_mut() {
                let cleaned = clean(&message, &mut draft.applied);
                draft.parts.push(format!("assistant: {}", cleaned.trim()));
                draft.answered = true;
            }
        }
    }
    if !valid_session_id(&session.session_id) {
        return Err(Error::bad("Rollout names no valid session id"));
    }
    close(drafts, &mut session);
    Ok(session)
}

/// A Muse Code record's time (`recorded_at`, microseconds since 1970) as
/// RFC 3339.
fn muse_stamp(record: &Value) -> Option<String> {
    let micros = record["recorded_at"].as_i64()?;
    chrono::DateTime::from_timestamp_micros(micros)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}

/// The record kinds that carry Muse Code tool outputs.
const MUSE_TOOL_RESULTS: [&str; 4] = [
    "tool_result",
    "tool_result_batch_committed",
    "tool_results_committed",
    "tool_result_committed",
];

/// Parse a Muse Code session log
/// (`~/.local/share/muse/sessions/YYYY/MM/DD/<session>/session.jsonl`).
/// Every line is an envelope whose `stream` names the session
/// (`{"kind":"session","id":…}`) and whose `payload` holds the record; a
/// run's records carry their event in `payload.event` (`payload.kind` is
/// `run`), the shape Muse Code's own session-evidence projection reads, and
/// a run stream's records (an export's) carry it as the payload itself:
/// * a run's `started` event holds the person's prompt and starts a turn;
/// * `assistant_message_committed` holds an answer's text;
/// * `assistant_tool_calls_committed` holds `tool_calls` (`name`, `args`,
///   `call_id`) and the `tool_result…` events their outputs;
/// * `terminal` ends the run, which completes the turn;
/// * `runtime.session.metadata` names the session's `workspace_root`.
///
/// Sub-agents keep their own logs (`subagent/<id>/session.jsonl`), which
/// are not turns of the person's session ([`transcripts`] skips them), and
/// reasoning is never stored.
pub fn parse_muse(text: &str) -> Result<Session> {
    let mut session = Session::default();
    let mut drafts: Vec<Draft> = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    // Inside a run whose prompt was private only: its events are skipped,
    // never added to the turn before it.
    let mut private_run = false;
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if session.session_id.is_empty()
            && record["stream"]["kind"] == "session"
            && let Some(id) = record["stream"]["id"].as_str()
        {
            session.session_id = id.to_string();
        }
        let payload = &record["payload"];
        let payload_type = record["payload_type"].as_str().unwrap_or("");
        if payload_type == "runtime.session.metadata" {
            if let Some(root) = payload["workspace_root"]
                .as_str()
                .or(payload["record"]["workspace_root"].as_str())
            {
                session.cwd = Some(root.to_string());
            }
            if session.session_id.is_empty()
                && let Some(id) = payload["session_id"].as_str()
            {
                session.session_id = id.to_string();
            }
            continue;
        }
        // A session log's run record nests its event; a run stream's
        // record is the event.
        let nested = payload["event"].is_object();
        let event = if nested { &payload["event"] } else { payload };
        let kind = event["kind"].as_str().unwrap_or("");
        match kind {
            "context_projection_checkpoint" => {
                if session.cwd.is_none()
                    && let Some(root) = event["session_metadata"]["workspace_root"].as_str()
                {
                    session.cwd = Some(root.to_string());
                }
            }
            "started" => {
                let run = if nested {
                    payload["kind"] == "run"
                } else {
                    payload_type == "agent.run"
                };
                let Some(prompt) = event["prompt"].as_str().filter(|_| run) else {
                    continue;
                };
                if prompt.trim().is_empty() || protocol_payload(&without_reminders(prompt)) {
                    continue;
                }
                let mut draft = Draft {
                    started_at: muse_stamp(&record),
                    ..Draft::default()
                };
                let cleaned = clean(prompt, &mut draft.applied);
                private_run = cleaned.trim().is_empty();
                if private_run {
                    continue;
                }
                draft.prompt = cleaned.trim().to_string();
                draft.parts.push(format!("user: {}", cleaned.trim()));
                drafts.push(draft);
            }
            "assistant_message_committed" => {
                let Some(draft) = drafts.last_mut().filter(|_| !private_run) else {
                    continue;
                };
                let text = block_text(&event["text"]);
                if text.trim().is_empty() {
                    continue;
                }
                let cleaned = clean(&text, &mut draft.applied);
                draft.parts.push(format!("assistant: {}", cleaned.trim()));
                draft.answered = true;
            }
            "assistant_tool_calls_committed" => {
                let Some(draft) = drafts.last_mut().filter(|_| !private_run) else {
                    continue;
                };
                for call in event["tool_calls"].as_array().into_iter().flatten() {
                    let name = clean(call["name"].as_str().unwrap_or("tool"), &mut draft.applied);
                    let input = call
                        .get("args")
                        .or(call.get("arguments"))
                        .or(call.get("input"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let parsed = input
                        .as_str()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .unwrap_or_else(|| input.clone());
                    paths_of(&parsed, &mut draft.files);
                    let shown = tool_text("input", &compact(&input), &mut draft.applied);
                    draft.parts.push(format!("tool {name}: {shown}"));
                    if !draft.tools.contains(&name) {
                        draft.tools.push(name.clone());
                    }
                    if let Some(id) = call["call_id"].as_str().or(call["id"].as_str()) {
                        names.insert(id.to_string(), name);
                        draft.open_calls.insert(id.to_string());
                    }
                    draft.answered = true;
                }
            }
            kind if MUSE_TOOL_RESULTS.contains(&kind) => {
                let Some(draft) = drafts.last_mut().filter(|_| !private_run) else {
                    continue;
                };
                let results: Vec<&Value> = match event["results"].as_array() {
                    Some(results) => results.iter().collect(),
                    None => vec![event],
                };
                for result in results {
                    let id = result["tool_call_id"]
                        .as_str()
                        .or(result["call_id"].as_str())
                        .unwrap_or("")
                        .to_string();
                    draft.open_calls.remove(&id);
                    let name = names.get(&id).cloned().unwrap_or_else(|| "tool".into());
                    if let Some(code) = result["exit_code"]
                        .as_i64()
                        .or(result["metadata"]["exit_code"].as_i64())
                    {
                        draft.exit_codes.push(code);
                    }
                    let raw = ["text", "output", "result", "content"]
                        .iter()
                        .map(|key| &result[*key])
                        .find(|value| !value.is_null())
                        .unwrap_or(&Value::Null);
                    let body = tool_text("output", &block_text(raw), &mut draft.applied);
                    draft.parts.push(format!("tool {name} output: {body}"));
                }
            }
            "terminal" => {
                // The run ended: its turn is complete, answered or not.
                if let Some(draft) = drafts.last_mut().filter(|_| !private_run) {
                    draft.answered = true;
                    draft.open_calls.clear();
                }
            }
            _ => {}
        }
    }
    if !valid_session_id(&session.session_id) {
        return Err(Error::bad("Session log names no valid session id"));
    }
    close(drafts, &mut session);
    Ok(session)
}

pub fn parse(client: Client, text: &str) -> Result<Session> {
    match client {
        Client::ClaudeCode => parse_claude_code(text),
        Client::Codex => parse_codex(text),
        Client::Muse => parse_muse(text),
    }
}

/// The policy recorded on every captured document.
pub fn capture_policy(applied: &Applied) -> Value {
    json!({
        "private_spans": "dropped",
        "credentials": CREDENTIALS_POLICY,
        "redaction_rules": REDACTION_RULES,
        "tool_text_cap_bytes": TOOL_TEXT_CAP,
        "otherwise": "verbatim",
        "private_spans_dropped": applied.private_spans,
        "credentials_redacted": applied.credentials,
        "tool_texts_elided": applied.elided,
    })
}

/// Connector document id of a turn.
pub fn turn_id(client: Client, session: &str, turn: usize) -> String {
    format!("{}:{session}:{turn:04}", client.as_str())
}

/// JSONL-import documents for every completed turn. The working folder,
/// branch, touched paths and tool names go through [`clean`] like the turn's text, and
/// count in its policy.
pub fn documents(client: Client, session: &Session) -> Vec<Value> {
    session
        .turns
        .iter()
        .map(|turn| {
            let mut applied = turn.applied.clone();
            let cwd = session.cwd.as_deref().map(|c| clean(c, &mut applied));
            let branch = session.branch.as_deref().map(|b| clean(b, &mut applied));
            let files: BTreeSet<String> = turn
                .files
                .iter()
                .map(|f| clean(f, &mut applied))
                .filter(|f| !f.trim().is_empty())
                .collect();
            let tools: Vec<String> = turn
                .tools
                .iter()
                .map(|t| clean(t, &mut applied))
                .collect();
            let short: String = session.session_id.chars().take(8).collect();
            let mut prompt: String = turn.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
            if prompt.chars().count() > 80 {
                prompt = prompt.chars().take(80).collect::<String>() + "…";
            }
            let stamp = turn
                .started_at
                .as_deref()
                .filter(|t| graphicle_memory::temporal::instant(t).is_ok());
            json!({
                "id": turn_id(client, &session.session_id, turn.index),
                "title": format!("{} session {short} · turn {} · {prompt}", client.label(), turn.index),
                "content": turn.text,
                "source_timestamp": stamp,
                "metadata": {
                    "client": client.as_str(),
                    "session_id": session.session_id,
                    "turn": turn.index,
                    "cwd": cwd,
                    "git_branch": branch,
                    "files_touched": files,
                    "tools": tools,
                    "exit_codes": turn.exit_codes,
                    "capture_policy": capture_policy(&applied),
                },
            })
        })
        .collect()
}

/// `(client, session, turn)` of a captured document id.
fn turn_of(document: &str) -> Option<(&str, &str, usize)> {
    let (rest, turn) = document.rsplit_once(':')?;
    let (client, session) = rest.split_once(':')?;
    Some((client, session, turn.parse().ok()?))
}

/// Tombstone name that blocks every later turn of a forgotten session.
fn session_marker(client: Client, session: &str) -> String {
    format!("{}:{session}:*", client.as_str())
}

/// Session-wide tombstone to check in the same transaction as a turn import.
pub(crate) fn document_session_marker(document: &str) -> Option<String> {
    let (client, session, _) = turn_of(document)?;
    let parsed = Client::parse(client).ok()?;
    (parsed.as_str() == client).then(|| session_marker(parsed, session))
}

/// The repository's agent-sessions connector (`id`, `state`), if any.
fn find_connector(db: &Connection, repository: &str) -> Result<Option<Value>> {
    one(
        db,
        "SELECT id,state FROM am_connectors WHERE repository_id=? AND kind='jsonl' AND name=? ORDER BY created_at,id LIMIT 1",
        params![repository, CONNECTOR_NAME],
    )
}

impl Store {
    /// The project's agent-sessions connector and its state. Created on first
    /// use inside the lookup's write transaction, so concurrent hooks agree
    /// on one connector; creating it needs admin permission.
    pub fn agent_connector(
        &self,
        workspace: &str,
        token: &str,
        repository: &str,
    ) -> Result<(String, String)> {
        self.authorized(workspace, token, "collect", |db, p| {
            let repository = repo(db, p, repository)?;
            let identifier = s(&repository, "id");
            if let Some(row) = find_connector(db, identifier)? {
                return Ok((s(&row, "id").to_string(), s(&row, "state").to_string()));
            }
            if !p.permits("admin") {
                return Err(Error::denied());
            }
            let created = id();
            db.execute(
                "INSERT INTO am_connectors(id,repository_id,name,kind,config,credential_env,state,created_at) VALUES(?,?,?,'jsonl',?,NULL,'active',?)",
                params![
                    created,
                    identifier,
                    CONNECTOR_NAME,
                    json!({"acl":{"workspace_readers":false,"credentials":[]}}).to_string(),
                    now()
                ],
            )?;
            Ok((created, "active".to_string()))
        })
    }

    /// Import the completed turns of one transcript that are not stored yet.
    pub fn capture_transcript(
        &self,
        workspace: &str,
        token: &str,
        repository: &str,
        client: Client,
        transcript: &str,
    ) -> Result<Value> {
        self.capture_session(
            workspace,
            token,
            repository,
            client,
            &parse(client, transcript)?,
        )
    }

    /// [`Store::capture_transcript`] for an already parsed transcript.
    pub fn capture_session(
        &self,
        workspace: &str,
        token: &str,
        repository: &str,
        client: Client,
        session: &Session,
    ) -> Result<Value> {
        if !valid_session_id(&session.session_id) {
            return Err(Error::bad("Invalid session id"));
        }
        let (connector, state) = self.agent_connector(workspace, token, repository)?;
        let prefix = format!("{}:{}:", client.as_str(), session.session_id);
        let (stored, blocked): (BTreeMap<String, String>, bool) = self.authorized_read(workspace, token, "collect", |db, _| {
            let stored = rows(
                db,
                "SELECT id,sha256 FROM am_connector_docs WHERE connector_id=? AND substr(id,1,length(?2))=?2",
                params![connector, prefix],
            )?
            .into_iter()
            .map(|r| (s(&r, "id").to_string(), s(&r, "sha256").to_string()))
            .collect();
            let blocked = crate::deletion::forgotten(db, &connector, &session_marker(client, &session.session_id))?;
            Ok((stored, blocked))
        })?;
        let documents = documents(client, session);
        let total = documents.len();
        let applied = documents.iter().fold(Applied::default(), |mut all, d| {
            let policy = &d["metadata"]["capture_policy"];
            let n = |key: &str| policy[key].as_u64().unwrap_or(0) as usize;
            all.private_spans += n("private_spans_dropped");
            all.credentials += n("credentials_redacted");
            all.elided += n("tool_texts_elided");
            all
        });
        let fresh: Vec<Value> = documents
            .into_iter()
            .filter(|d| {
                stored.get(s(d, "id")).map(String::as_str)
                    != Some(graphicle_memory::text::sha256(s(d, "content").as_bytes()).as_str())
            })
            .collect();
        let mut out = json!({
            "client": client.as_str(),
            "session_id": session.session_id,
            "cwd": session.cwd.as_deref().map(|c| clean(c, &mut Applied::default())),
            "connector_id": connector,
            "turns_seen": session.seen,
            "turns_completed": total,
            "unchanged": total - fresh.len(),
            "imported": 0,
            "forgotten_skipped": 0,
            "session_forgotten": blocked,
            "paused": state != "active",
            "capture_policy": capture_policy(&applied),
        });
        if blocked || state != "active" {
            out["unchanged"] = json!(0);
            return Ok(out);
        }
        // Short import transactions: at most 200 turns or 16 MiB each.
        let (mut imported, mut skipped) = (0, 0);
        let mut batch: Vec<Value> = Vec::new();
        let mut bytes = 0;
        let mut pending = fresh.into_iter().peekable();
        while let Some(document) = pending.next() {
            bytes += s(&document, "content").len();
            batch.push(document);
            let full = batch.len() >= 200
                || pending
                    .peek()
                    .is_some_and(|next| bytes + s(next, "content").len() > 16 * 1024 * 1024);
            if full || pending.peek().is_none() {
                let result = self.import_documents(
                    workspace,
                    token,
                    &json!({"repository_id":repository,"connector_id":connector,"documents":std::mem::take(&mut batch),"mode":"delta"}),
                )?;
                imported += result["imported"].as_u64().unwrap_or(0);
                skipped += result["forgotten_skipped"].as_u64().unwrap_or(0);
                bytes = 0;
            }
        }
        out["imported"] = json!(imported);
        out["forgotten_skipped"] = json!(skipped);
        Ok(out)
    }

    /// `session.forget`: forget every captured turn of a session through
    /// certified deletion (one receipt per batch) and block its later turns.
    pub fn forget_session(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let repository = crate::string(args, "repository_id", 100)?.to_string();
        let client = Client::parse(crate::string(args, "client", 30)?)?;
        let session = crate::string(args, "session_id", 100)?;
        if !valid_session_id(session) {
            return Err(Error::bad("Invalid session id"));
        }
        let (connector, _) = self.agent_connector(workspace, token, &repository)?;
        let prefix = format!("{}:{session}:", client.as_str());
        let mut forgotten = 0;
        let mut receipts = Vec::new();
        // Imports check the session block inside their write transaction,
        // including batches prepared before this call. Drain existing turns
        // in bounded receipts after installing that block.
        for round in 0..3 {
            let ids: Vec<String> = self.authorized(workspace, token, "admin", |db, p| {
                repo(db, p, &repository)?;
                if round == 0 {
                    crate::deletion::block(db, &connector, &session_marker(client, session))?;
                }
                Ok(rows(
                    db,
                    "SELECT id FROM am_connector_docs WHERE connector_id=? AND substr(id,1,length(?2))=?2 ORDER BY id",
                    params![connector, prefix],
                )?
                .iter()
                .map(|r| s(r, "id").to_string())
                .collect())
            })?;
            if ids.is_empty() {
                break;
            }
            for batch in ids.chunks(crate::deletion::MAX_SCOPE_DOCUMENTS) {
                let result = self.maintain(
                    workspace,
                    token,
                    "source.forget",
                    &json!({"repository_id":repository,"connector_id":connector,"document_ids":batch}),
                )?;
                receipts.push(result["receipt"].clone());
            }
            forgotten += ids.len();
        }
        Ok(
            json!({"forgotten_turns":forgotten,"session_id":session,"client":client.as_str(),
            "later_turns_blocked":true,"receipt":receipts.last().cloned().unwrap_or(Value::Null),"receipts":receipts}),
        )
    }

    /// `session.timeline` (read): the captured turns of a session (the latest
    /// by default) around an anchor turn, as an index — title, time and
    /// source id; `read_project_source` returns the details.
    pub fn session_timeline(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let before = crate::integer(args, "before", 3, 20)?;
        let after = crate::integer(args, "after", 3, 20)?;
        self.authorized_read(workspace, token, "read", |db, p| {
            let repository = repo(db, p, crate::string(args, "repository_id", 100)?)?;
            let Some(connector) = find_connector(db, s(&repository, "id"))? else {
                return Ok(json!({"sessions":[],"turns":[],"captured":false}));
            };
            let prefix = format!("connector:{}:", s(&connector, "id"));
            let mut turns: Vec<(String, String, usize, String, Value)> = Vec::new();
            for doc in crate::memory::documents(db, &repository, p)? {
                let Some(document) = s(&doc, "id").strip_prefix(&prefix) else {
                    continue;
                };
                let Some((client, session, turn)) = turn_of(document) else {
                    continue;
                };
                turns.push((
                    session.to_string(),
                    client.to_string(),
                    turn,
                    s(&doc, "id").to_string(),
                    json!({"source_id":doc["id"],"turn":turn,"title":doc["title"],"time":doc["recorded_at"]}),
                ));
            }
            let mut sessions: BTreeMap<String, (String, Value, usize)> = BTreeMap::new();
            for (session, client, _, _, entry) in &turns {
                let slot = sessions
                    .entry(session.clone())
                    .or_insert((client.clone(), Value::Null, 0));
                slot.2 += 1;
                if entry["time"].as_str() > slot.1.as_str() {
                    slot.1 = entry["time"].clone();
                }
            }
            let anchor = args["anchor_source_id"].as_str();
            let chosen = args["session_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    anchor.and_then(|a| turns.iter().find(|t| t.3 == a).map(|t| t.0.clone()))
                })
                .or_else(|| {
                    sessions
                        .iter()
                        .max_by(|a, b| a.1.1.as_str().cmp(&b.1.1.as_str()).then(a.0.cmp(b.0)))
                        .map(|(id, _)| id.clone())
                });
            let mut listed: Vec<&(String, String, usize, String, Value)> = turns
                .iter()
                .filter(|t| Some(&t.0) == chosen.as_ref())
                .collect();
            listed.sort_by_key(|t| t.2);
            let center = anchor
                .and_then(|a| listed.iter().position(|t| t.3 == a))
                .unwrap_or(listed.len().saturating_sub(1));
            let from = center.saturating_sub(before);
            let to = (center + after + 1).min(listed.len());
            let mut recent: Vec<Value> = sessions
                .iter()
                .map(|(id, (client, time, count))| json!({"session_id":id,"client":client,"latest":time,"turns":count}))
                .collect();
            recent.sort_by(|a, b| b["latest"].as_str().cmp(&a["latest"].as_str()));
            recent.truncate(10);
            Ok(json!({
                "captured": true,
                "session_id": chosen,
                "turns": listed[from..to].iter().map(|t| t.4.clone()).collect::<Vec<_>>(),
                "turns_in_session": listed.len(),
                "sessions": recent,
                "details": "read_project_source with a source_id returns the full turn",
            }))
        })
    }

    /// Session-start context: a line on when to use Graphicle's tools and
    /// when grep is enough ([`crate::agent_instructions::SESSION_ROUTING`]),
    /// then open work-state items when an agent recorded any (labelled as
    /// unreviewed), reviewed, current memories (title and id), the stale
    /// count and the last captured turns, within [`START_CONTEXT_CHARS`].
    /// Drafts and observer notes never appear.
    ///
    /// Only the line when there is nothing to report: no reviewed memory, no
    /// open work and no stale memory. Captured turns alone do not make a
    /// note (recall reads them), so a session starts with the line alone
    /// until the project holds something reviewed or open.
    pub fn session_start_context(
        &self,
        workspace: &str,
        token: &str,
        repository: &str,
    ) -> Result<String> {
        let (open_work, memories, stale, recent) =
            self.authorized_read(workspace, token, "read", |db, p| {
                let repository = repo(db, p, repository)?;
                let open_work = crate::work_state::start_section(
                    db,
                    s(&repository, "id"),
                    chrono::Utc::now().timestamp_millis(),
                    p.memory_scope(),
                )?;
                let mut reviewed = Vec::new();
                let mut stale = 0usize;
                for memory in crate::memory::list(db, &repository, p, false)? {
                    if memory["state"] != "reviewed" {
                        continue;
                    }
                    if memory["stale"] == true {
                        stale += 1;
                        continue;
                    }
                    reviewed.push((
                        s(&memory, "title").to_string(),
                        s(&memory, "id").to_string(),
                    ));
                }
                let connector = find_connector(db, s(&repository, "id"))?;
                let mut turns: Vec<(String, String, String)> = Vec::new();
                if let Some(connector) = connector {
                    let prefix = format!("connector:{}:", s(&connector, "id"));
                    for doc in crate::memory::documents(db, &repository, p)? {
                        if s(&doc, "id").starts_with(&prefix) {
                            turns.push((
                                s(&doc, "recorded_at").to_string(),
                                s(&doc, "title").to_string(),
                                s(&doc, "id").to_string(),
                            ));
                        }
                    }
                }
                turns.sort_by(|a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)));
                turns.truncate(5);
                Ok((open_work, reviewed, stale, turns))
            })?;
        let mut out = format!("{}\n", crate::agent_instructions::SESSION_ROUTING);
        if open_work.is_none() && memories.is_empty() && stale == 0 {
            return Ok(out);
        }
        out.push_str(
            "Graphicle project memory. Reviewed memories are current; cite sources with read_project_source before relying on them.\n",
        );
        let push = |out: &mut String, line: String| {
            if out.chars().count() + line.chars().count() < START_CONTEXT_CHARS {
                out.push_str(&line);
                out.push('\n');
                true
            } else {
                false
            }
        };
        if let Some(section) = open_work {
            push(&mut out, section);
        }
        if memories.is_empty() {
            push(&mut out, "No reviewed memories yet.".into());
        } else {
            push(&mut out, "Reviewed memories:".into());
            for (title, id) in &memories {
                if !push(&mut out, format!("- {title} (memory {id})")) {
                    push(&mut out, "- … more in project_memory".into());
                    break;
                }
            }
        }
        if stale > 0 {
            push(
                &mut out,
                format!(
                    "{stale} reviewed memories are stale (their sources changed) and are left out."
                ),
            );
        }
        if !recent.is_empty() {
            push(
                &mut out,
                "Recent captured turns (session_timeline for more):".into(),
            );
            for (time, title, id) in &recent {
                push(&mut out, format!("- {time} {title} ({id})"));
            }
        }
        Ok(out)
    }
}

/// The project whose registered folder contains `cwd` (nearest ancestor,
/// through recorded folders and `local:` keys: [`crate::folders`]). Never the
/// saved default: a session outside every registered folder is not captured,
/// and neither is one in a folder whose project was never synced (one
/// `graphicle pr` registered) or is not readable with this access key.
pub fn project_for_cwd(
    store: &Store,
    session: &crate::local::Session,
    cwd: &std::path::Path,
) -> Result<Option<String>> {
    Ok(store
        .project_for_path(&session.workspace, &session.capability, cwd)?
        .map(|found| found.id))
}

/// Folders under a client's transcript root that hold no session of a
/// person's: Muse Code's sub-agent logs (`<session>/subagent/…`).
pub fn skipped_folders(client: Client) -> &'static [&'static str] {
    match client {
        Client::Muse => &["subagent"],
        Client::ClaudeCode | Client::Codex => &[],
    }
}

/// Transcript files under `root` (`*.jsonl`), newest first, at most `limit`;
/// folders named in `skip` are not entered.
pub fn transcripts(
    root: &std::path::Path,
    since: Option<std::time::SystemTime>,
    limit: usize,
    skip: &[&str],
) -> Vec<std::path::PathBuf> {
    let mut found: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() && !meta.file_type().is_symlink() {
                if !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| skip.contains(&name))
                {
                    stack.push(path);
                }
            } else if meta.is_file()
                && path.extension().is_some_and(|e| e == "jsonl")
                && meta.len() <= crate::limits::current().transcript_bytes as u64
            {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                if since.is_none_or(|s| modified >= s) {
                    found.push((modified, path));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.truncate(limit);
    found.into_iter().map(|(_, p)| p).collect()
}

/// Default transcript root of a client.
pub fn default_root(client: Client) -> Option<std::path::PathBuf> {
    let home = crate::platform::home_dir();
    match client {
        Client::ClaudeCode => std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|d| !d.is_empty())
            .map(|d| std::path::PathBuf::from(d).join("projects"))
            .or_else(|| home.map(|h| h.join(".claude/projects"))),
        Client::Codex => std::env::var_os("CODEX_HOME")
            .filter(|d| !d.is_empty())
            .map(|d| std::path::PathBuf::from(d).join("sessions"))
            .or_else(|| home.map(|h| h.join(".codex/sessions"))),
        // Muse Code keeps its data under the XDG data folder on every
        // platform.
        Client::Muse => std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/share")))
            .map(|d| d.join("muse/sessions")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_strips_private_spans_redacts_and_elides() {
        let mut applied = Applied::default();
        let text = clean(
            "keep <private>my diagnosis</private> token ghp_0123456789abcdefghijklmnopqrstuvwxyz and password=hunter2 <system-reminder>noise</system-reminder>",
            &mut applied,
        );
        assert!(!text.contains("diagnosis") && !text.contains("noise"));
        assert!(
            !text.contains("ghp_") && !text.contains("hunter2"),
            "{text}"
        );
        assert_eq!((applied.private_spans, applied.credentials), (2, 2));
        let unclosed = clean("public <private> everything after", &mut applied);
        assert_eq!(unclosed.trim(), "public");
        let long = "x".repeat(TOOL_TEXT_CAP + 1);
        let elided = tool_text("output", &long, &mut applied);
        assert!(
            elided.starts_with("[tool output: 16385 bytes, sha256 "),
            "{elided}"
        );
        assert_eq!(applied.elided, 1);
    }

    /// The working folder, branch and touched paths are cleaned like the
    /// turn's text and count in its policy; the parsed session keeps the real
    /// folder, which finds the project.
    #[test]
    fn working_folder_branch_and_paths_are_cleaned() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let key = format!("sk-proj-{}", "Zx9".repeat(8));
        let cwd = format!("/home/dev/{token}/app");
        let record = |kind: &str, message: Value| {
            json!({"type":kind,"sessionId":"s-1","cwd":cwd,"gitBranch":format!("fix/{token}"),
                "timestamp":"2026-11-30T10:00:00Z","message":message})
        };
        let transcript = [
            record("user", json!({"role":"user","content":"Read the file"})),
            record(
                "assistant",
                json!({"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read",
                    "input":{"file_path":format!("deploy/{key}.env")}}]}),
            ),
            record(
                "user",
                json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}),
            ),
            record(
                "assistant",
                json!({"role":"assistant","content":[{"type":"text","text":"Done."}]}),
            ),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let session = parse_claude_code(&transcript).unwrap();
        assert_eq!(session.cwd.as_deref(), Some(cwd.as_str()));
        let documents = documents(Client::ClaudeCode, &session);
        assert_eq!(documents.len(), 1);
        let text = documents[0].to_string();
        assert!(!text.contains(&token) && !text.contains(&key), "{text}");
        let metadata = &documents[0]["metadata"];
        assert_eq!(metadata["cwd"], "/home/dev/[credential redacted]/app");
        assert_eq!(metadata["git_branch"], "fix/[credential redacted]");
        assert_eq!(
            metadata["files_touched"],
            json!(["deploy/[credential redacted].env"])
        );
        // The key in the tool input and in the path, the token in the folder
        // and in the branch.
        let policy = &metadata["capture_policy"];
        assert_eq!(policy["credentials_redacted"], 4, "{policy}");
        assert_eq!(policy["credentials"], CREDENTIALS_POLICY);
        assert_eq!(policy["redaction_rules"], REDACTION_RULES);
    }

    /// A Muse Code session log as its own session-evidence projection
    /// reads it: run records nest their event; a metadata record names the
    /// workspace.
    pub(crate) fn muse_log(session: &str, workspace: &str, finished: bool) -> String {
        let record = |sequence: u64, payload_type: &str, payload: Value| {
            json!({"schema_version":1,"id":format!("r{sequence}"),
                "stream":{"kind":"session","id":session},"sequence":sequence,
                "recorded_at":1_793_000_000_000_000_u64 + sequence,"record_type":"event",
                "durability":"durable","payload_type":payload_type,"payload":payload})
            .to_string()
        };
        let run = |event: Value| json!({"kind":"run","run_id":"run-1","event":event});
        let mut lines = vec![
            record(
                1,
                "runtime.session.metadata",
                json!({"workspace_root":workspace}),
            ),
            record(
                2,
                "agent.run",
                run(json!({"kind":"started",
                "prompt":"Why does the cache key include the tokenizer? <system-reminder>noise</system-reminder>"})),
            ),
            record(
                3,
                "agent.run",
                run(json!({"kind":"reasoning_committed","text":"secret thoughts"})),
            ),
            record(
                4,
                "agent.run",
                run(
                    json!({"kind":"assistant_tool_calls_committed","tool_calls":[
                {"name":"mcp__graphicle__pack","args":"{\"question\":\"cache key\",\"path\":\"src/pack.rs\"}","call_id":"c1"}]}),
                ),
            ),
            record(
                5,
                "agent.run",
                run(
                    json!({"kind":"tool_result","call_id":"c1","text":"src/pack.rs:10 key = sha(tokenizer)"}),
                ),
            ),
            record(
                6,
                "agent.run",
                run(json!({"kind":"assistant_message_committed",
                "text":"Because the tokenizer changes the token count (src/pack.rs:10)."})),
            ),
            record(
                7,
                "agent.run",
                run(json!({"kind":"terminal","terminal":"completed"})),
            ),
            record(
                8,
                "agent.run",
                run(json!({"kind":"started","prompt":"Now rename it"})),
            ),
            record(
                9,
                "agent.run",
                run(
                    json!({"kind":"assistant_tool_calls_committed","tool_calls":[
                {"name":"exec_command","args":{"cmd":"sed -i s/a/b/ src/pack.rs"},"call_id":"c2"}]}),
                ),
            ),
        ];
        if finished {
            lines.push(record(
                10,
                "agent.run",
                run(json!({"kind":"tool_results_committed",
                "results":[{"tool_call_id":"c2","output":"","exit_code":0}]})),
            ));
            lines.push(record(
                11,
                "agent.run",
                run(json!({"kind":"assistant_message_committed","text":"Renamed."})),
            ));
            lines.push(record(
                12,
                "agent.run",
                run(json!({"kind":"terminal","terminal":"completed"})),
            ));
        }
        lines.join("\n") + "\n"
    }

    #[test]
    fn parses_a_muse_code_session_log() {
        let session = parse_muse(&muse_log("6a1f-77", "/w/repo", false)).unwrap();
        assert_eq!(session.session_id, "6a1f-77");
        assert_eq!(session.cwd.as_deref(), Some("/w/repo"));
        // The second run has an open tool call: only the first is complete.
        assert_eq!((session.seen, session.turns.len()), (2, 1));
        let turn = &session.turns[0];
        assert_eq!(turn.prompt, "Why does the cache key include the tokenizer?");
        assert!(
            turn.text.contains("tool mcp__graphicle__pack: "),
            "{}",
            turn.text
        );
        assert!(
            turn.text
                .contains("tool mcp__graphicle__pack output: src/pack.rs:10")
        );
        assert!(turn.text.contains("assistant: Because the tokenizer"));
        assert!(!turn.text.contains("noise") && !turn.text.contains("secret thoughts"));
        assert_eq!(turn.applied.private_spans, 1);
        assert!(turn.files.contains("src/pack.rs"));
        assert_eq!(
            turn.started_at.as_deref(),
            Some("2026-10-26T07:33:20.000002Z")
        );
        let finished = parse_muse(&muse_log("6a1f-77", "/w/repo", true)).unwrap();
        assert_eq!(finished.turns.len(), 2);
        assert_eq!(finished.turns[1].exit_codes, vec![0]);
        assert_eq!(finished.turns[1].tools, vec!["exec_command".to_string()]);
        assert!(parse_muse("{}\n").is_err());
        // A run stream's records (an export's) carry the event as the payload.
        let flat = [
            json!({"stream":{"kind":"session","id":"s-2"},"payload_type":"agent.run",
                "payload":{"kind":"started","prompt":"What prints the total?"}}),
            json!({"stream":{"kind":"session","id":"s-2"},"payload_type":"agent.run",
                "payload":{"kind":"assistant_message_committed","text":"tariff.py prints it."}}),
            json!({"stream":{"kind":"session","id":"s-2"},"payload_type":"agent.run",
                "payload":{"kind":"terminal","terminal":"completed"}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let flat = parse_muse(&flat).unwrap();
        assert_eq!(flat.turns.len(), 1);
        assert_eq!(flat.turns[0].prompt, "What prints the total?");
    }

    #[test]
    fn only_a_lone_task_notification_is_a_protocol_notice() {
        let notice = "<task-notification>\n<task-id>b7</task-id>\n<status>completed</status>\n</task-notification>";
        for yes in [
            notice.to_string(),
            format!("  \n{notice}\n\t"),
            "<task-notification id=\"b7\" kind='bash'><summary>done</summary></task-notification>"
                .to_string(),
            "<task-notification></task-notification>".to_string(),
            "<task-notification-v2>done</task-notification>".to_string(),
        ] {
            assert!(protocol_payload(&yes), "{yes:?}");
        }
        for no in [
            String::new(),
            "Run the tests".to_string(),
            format!("{notice}\nNow read its output."),
            format!("About this: {notice}"),
            "<task-notifications>done</task-notifications>".to_string(),
            "<task-notification_x>done</task-notification>".to_string(),
            "<task-notification>done</task-notification >".to_string(),
            "<task-notification>done".to_string(),
            "<task-notification>a<task-notification>b</task-notification></task-notification>"
                .to_string(),
            "<task-notification>a</task-notification><task-notification>b</task-notification>"
                .to_string(),
            "<task-notification".to_string(),
            format!(
                "<task-notification>{}</task-notification>",
                "x".repeat(256 * 1024)
            ),
        ] {
            assert!(!protocol_payload(&no), "{no:?}");
        }
        let edge = format!(
            "<task-notification>{}</task-notification>",
            "x".repeat(256 * 1024 - 39)
        );
        assert_eq!(edge.len(), 256 * 1024);
        assert!(protocol_payload(&edge));
    }

    fn transcript(records: &[Value]) -> String {
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A Muse Code run stream's record (an export's): the payload is the event.
    fn muse_event(payload: Value) -> Value {
        json!({"stream":{"kind":"session","id":"s-1"},"payload_type":"agent.run","payload":payload})
    }

    /// A tool's name is cleaned where the turn's text names it, not only in
    /// the metadata, and counts once.
    #[test]
    fn tool_names_are_cleaned_in_the_turn_text() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let name = format!("mcp:{token}:query");
        let claude = [
            json!({"type":"user","sessionId":"s-1","message":{"role":"user","content":"Run the query"}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"tool_use","id":"t1","name":name,"input":{}}]}}),
            json!({"type":"user","sessionId":"s-1","message":{"role":"user",
                "content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"text","text":"Done."}]}}),
        ];
        let codex = [
            json!({"type":"session_meta","payload":{"id":"s-1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Run the query"}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":name,"arguments":"{}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"Done."}}),
        ];
        let muse = [
            muse_event(json!({"kind":"started","prompt":"Run the query"})),
            muse_event(json!({"kind":"assistant_tool_calls_committed",
                "tool_calls":[{"name":name,"args":"{}","call_id":"c1"}]})),
            muse_event(json!({"kind":"tool_result","call_id":"c1","text":"ok"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"Done."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
        ];
        for (client, records) in [
            (Client::ClaudeCode, &claude[..]),
            (Client::Codex, &codex[..]),
            (Client::Muse, &muse[..]),
        ] {
            let session = parse(client, &transcript(records)).unwrap();
            let documents = documents(client, &session);
            assert_eq!(documents.len(), 1, "{client:?}");
            let stored = documents[0].to_string();
            assert!(!stored.contains(&token), "{stored}");
            let content = s(&documents[0], "content");
            assert!(
                content.contains("tool mcp:[credential redacted]:query output: ok"),
                "{content}"
            );
            let metadata = &documents[0]["metadata"];
            assert_eq!(
                metadata["tools"],
                json!(["mcp:[credential redacted]:query"])
            );
            assert_eq!(
                metadata["capture_policy"]["credentials_redacted"], 1,
                "{client:?}"
            );
        }
    }

    /// A `<private>` span ends at its own closing tag, nested ones too, and
    /// only a tag of that name opens one: code that writes `<PrivateKey>`
    /// keeps its text.
    #[test]
    fn hidden_spans_end_at_their_own_closing_tag() {
        let mut applied = Applied::default();
        for text in [
            "a <private>one <system-reminder>hook</system-reminder> two</private> b",
            "a <private>one <private>two</private> three</private> b",
            "a <PRIVATE class=\"x\">one</Private > b",
            "a <system-reminder>one <private>two</private></system-reminder> b",
        ] {
            assert_eq!(strip_private(text, &mut applied), "a  b", "{text}");
        }
        assert_eq!(applied.private_spans, 4);
        for code in [
            "fn load() -> Result<PrivateKey, Error> { Ok(key) }",
            "Run ssh-add <private-key> first, then <PrivateRoute path=\"/\" />.",
            "a stray </private> and </system-reminder > stay",
            "an unclosed <system-reminder> stays",
        ] {
            let mut applied = Applied::default();
            assert_eq!(strip_private(code, &mut applied), code);
            assert_eq!(applied.private_spans, 0, "{code}");
        }
        let mut applied = Applied::default();
        assert_eq!(
            strip_private("keep <private>hide <PrivateKey> all", &mut applied),
            "keep "
        );
        assert_eq!(applied.private_spans, 1);
    }

    /// A path a tool call names inside a `<private>` span is not recorded.
    #[test]
    fn paths_inside_private_spans_are_not_recorded() {
        let codex = [
            json!({"type":"session_meta","payload":{"id":"s-1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Patch it"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"apply_patch",
                "input":"<private>\n*** Add File: deals/acquisition.md\n+confidential\n</private>\n*** Update File: src/lib.rs\n"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":"ok"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"Done."}}),
        ];
        let session = parse_codex(&transcript(&codex)).unwrap();
        let patched = documents(Client::Codex, &session);
        let stored = patched[0].to_string();
        assert!(
            !stored.contains("acquisition") && !stored.contains("confidential"),
            "{stored}"
        );
        assert_eq!(
            patched[0]["metadata"]["files_touched"],
            json!(["src/lib.rs"])
        );
        let claude = [
            json!({"type":"user","sessionId":"s-1","message":{"role":"user","content":"Read it"}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"tool_use","id":"t1","name":"Read",
                    "input":{"file_path":"<private>notes/salary.md</private>"}}]}}),
            json!({"type":"user","sessionId":"s-1","message":{"role":"user",
                "content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"text","text":"Done."}]}}),
        ];
        let session = parse_claude_code(&transcript(&claude)).unwrap();
        let read = documents(Client::ClaudeCode, &session);
        assert!(!read[0].to_string().contains("salary"));
        assert_eq!(read[0]["metadata"]["files_touched"], json!([]));
    }

    /// A Muse Code run whose prompt is private only starts no turn, and what
    /// answers it is not added to the turn before.
    #[test]
    fn a_private_muse_run_is_not_added_to_the_turn_before() {
        let log = [
            muse_event(json!({"kind":"started","prompt":"First question"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"First answer."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
            muse_event(json!({"kind":"started","prompt":"<private>Hidden question</private>"})),
            muse_event(json!({"kind":"assistant_tool_calls_committed",
                "tool_calls":[{"name":"exec_command","args":{"cmd":"cat hidden.txt"},"call_id":"c9"}]})),
            muse_event(json!({"kind":"tool_result","call_id":"c9","text":"hidden output"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"The hidden answer."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
            muse_event(json!({"kind":"started","prompt":"Third question"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"Third answer."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
        ];
        let session = parse_muse(&transcript(&log)).unwrap();
        assert_eq!(session.turns.len(), 2);
        assert_eq!(
            session.turns[0].text,
            "user: First question\nassistant: First answer."
        );
        assert!(session.turns[0].files.is_empty());
        assert_eq!(
            session.turns[1].text,
            "user: Third question\nassistant: Third answer."
        );
    }

    /// A client's `<system-reminder>` beside a tool result is not a prompt:
    /// it does not split the turn it arrives in.
    #[test]
    fn a_reminder_beside_a_tool_result_starts_no_turn() {
        let claude = [
            json!({"type":"user","sessionId":"s-1","message":{"role":"user","content":"Fix it"}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/a.rs"}}]}}),
            json!({"type":"user","sessionId":"s-1","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":"ok"},
                {"type":"text","text":"<system-reminder>The file changed on disk.</system-reminder>"}]}}),
            json!({"type":"assistant","sessionId":"s-1","message":{"role":"assistant",
                "content":[{"type":"text","text":"Done."}]}}),
        ];
        let session = parse_claude_code(&transcript(&claude)).unwrap();
        assert_eq!((session.seen, session.turns.len()), (1, 1));
        let text = &session.turns[0].text;
        assert!(
            text.contains("tool Read output: ok") && text.ends_with("assistant: Done."),
            "{text}"
        );
        assert!(!text.contains("changed on disk"), "{text}");
    }

    /// An opening tag never runs past the next `<`, a tag name must end at
    /// `>`, `/`, whitespace or the end, and spans pair like brackets: a
    /// `<system-reminder` named in prose or code neither hides nor exposes
    /// a `<private>` span after it, and `"<private"` in code is no tag.
    #[test]
    fn hidden_tags_never_run_past_the_next_tag() {
        for (text, kept, spans) in [
            (
                "Check <system-reminder handling. <private>secret</private> done",
                "Check <system-reminder handling.  done",
                1,
            ),
            (
                "const TAG: &str = \"<system-reminder\";\n<private>my diagnosis</private>",
                "const TAG: &str = \"<system-reminder\";\n",
                1,
            ),
            (
                "<system-reminder a> <system-reminder <private>secret</private>",
                "<system-reminder a> <system-reminder ",
                1,
            ),
            (
                "<system-reminder>a <system-reminder b </system-reminder> c",
                " c",
                1,
            ),
            (
                "<private>check s.find(\"<private\")</private> keep the rest of this turn",
                " keep the rest of this turn",
                1,
            ),
            (
                "<system-reminder>capture.rs changed:\n+ \"a <system-reminder>x</system-reminder> b\"\nDo not revert.</system-reminder> after",
                " after",
                1,
            ),
            (
                "Verify that an unclosed <system-reminder> stays.\nAlso check batching.\n<system-reminder>Hook context</system-reminder>",
                "Verify that an unclosed <system-reminder> stays.\nAlso check batching.\n",
                1,
            ),
            (
                "a <system-reminder>x <private>y</system-reminder> secret</private> b",
                "a  b",
                1,
            ),
            (
                "match out.to_ascii_lowercase().find(\"<private\") {\n    Some(at) => out[..at].to_string(),\n    None => out.into_owned(),\n}",
                "match out.to_ascii_lowercase().find(\"<private\") {\n    Some(at) => out[..at].to_string(),\n    None => out.into_owned(),\n}",
                0,
            ),
        ] {
            let mut applied = Applied::default();
            assert_eq!(strip_private(text, &mut applied), kept, "{text}");
            assert_eq!(applied.private_spans, spans, "{text}");
            let mut again = Applied::default();
            assert_eq!(strip_private(kept, &mut again), kept, "{text}");
        }
        assert!(
            !clean(
                "Note: <system-reminder blocks are dropped. <private>my diagnosis</private>",
                &mut Applied::default()
            )
            .contains("diagnosis")
        );
        assert_eq!(
            without_reminders("x <private y <system-reminder>hook</system-reminder>"),
            "x <private y "
        );
        assert_eq!(
            without_reminders("a <system-reminder <private>s</private>"),
            "a <system-reminder <private>s</private>"
        );
        let mut files = BTreeSet::new();
        paths_of(
            &json!({"input": "\"<system-reminder\"\n<private>\n*** Add File: deals/acquisition.md\n</private>\n"}),
            &mut files,
        );
        assert!(files.is_empty(), "{files:?}");
    }

    /// Codex and Muse Code judge a message without its `<system-reminder>`
    /// blocks, as Claude Code does: a reminder alone starts no turn, and a
    /// preamble or protocol notice with a reminder before it is still one.
    #[test]
    fn messages_are_judged_without_their_reminders() {
        let codex = [
            json!({"type":"session_meta","payload":{"id":"s-1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
                {"type":"input_text","text":"<system-reminder>Active hook</system-reminder>"},
                {"type":"input_text","text":"<environment_context>\n  <cwd>/repo</cwd>\n</environment_context>"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Fix it"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":"<system-reminder>The file changed on disk.</system-reminder>"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":"<task-notification><status>completed</status></task-notification>\n<system-reminder>hook</system-reminder>"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"Done."}}),
        ];
        let session = parse_codex(&transcript(&codex)).unwrap();
        assert_eq!((session.seen, session.turns.len()), (1, 1));
        assert_eq!(session.turns[0].text, "user: Fix it\nassistant: Done.");
        let muse = [
            muse_event(json!({"kind":"started","prompt":"First question"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"First answer."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
            muse_event(json!({"kind":"started",
                "prompt":"<task-notification><status>completed</status></task-notification>\n<system-reminder>hook</system-reminder>"})),
            muse_event(json!({"kind":"assistant_message_committed","text":"Noted."})),
            muse_event(json!({"kind":"terminal","terminal":"completed"})),
        ];
        let session = parse_muse(&transcript(&muse)).unwrap();
        assert_eq!(session.seen, 1);
        assert!(
            session
                .turns
                .iter()
                .all(|turn| !turn.text.contains("task-notification")),
            "{:?}",
            session.turns
        );
    }
}
