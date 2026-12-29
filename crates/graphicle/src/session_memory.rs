//! What Claude Code's hooks can add from the project's memory beside code
//! context. Each is off unless the configuration turns it on
//! (`graphicle config set session_memory.<name> true`):
//!
//! - `decisions_in_prompts`: a prompt that asks what was decided earlier gets
//!   the reviewed memories that answer it ([`answer`], from the prompt hook of
//!   `setup --prompt-context`);
//! - `after_compaction`: the session that starts after a compaction gets the
//!   person's own first and latest request of the same conversation, quoted
//!   from its transcript ([`compaction_note`], from the session-start hook);
//! - `decisions_before_edits`: before a file is edited, the reviewed
//!   decisions linked to it ([`before_edit`], a hook that `connect
//!   claude-code --hooks` and `doctor --fix` install while this is on).
//!
//! Memory that does not fit the task makes an agent worse, so all three stay
//! silent rather than guess: only memories a member reviewed whose sources
//! have not changed, only those that name what the prompt or the edit is
//! about, few and short, each with its id and sources, and with the request
//! to check that it applies. Nothing here calls a model, stores text or stops
//! a tool.
use crate::capture::{self, Applied};
use crate::db::params;
use crate::model::SessionMemorySettings;
use crate::store::{Store, s};
use crate::{Result, claim_targets, local, memory, structured_memory};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Characters of a request quoted after a compaction.
const REQUEST_CHARS: usize = 700;
/// Bytes read from the start of a transcript for its first request, and from
/// its end for the latest.
const HEAD_BYTES: u64 = 8 * 1024 * 1024;
const TAIL_BYTES: u64 = 16 * 1024 * 1024;
/// Memories one note shows, and characters of each one's text.
const MAX_SHOWN: usize = 3;
const BODY_CHARS: usize = 500;
/// Characters a prompt needs to be a question about a decision.
const MIN_CHARS: usize = 12;
/// How long an edit waits for its decisions.
const EDIT_WAIT: Duration = Duration::from_millis(2_000);
/// The tools whose calls edit a file (the hook's matcher).
pub const EDIT_TOOLS: &str = "Edit|Write|MultiEdit|NotebookEdit";

/// The settings of the data folder `directory`; all off when there are none
/// or the file cannot be read.
pub fn settings(directory: &Path) -> SessionMemorySettings {
    let path = directory.join("models.json");
    if !path.is_file() {
        return SessionMemorySettings::default();
    }
    crate::model::Config::load(Some(&path))
        .ok()
        .and_then(|config| config.session_memory)
        .unwrap_or_default()
}

// ---------------------------------------------------------- after compaction

/// Openings of user records a client writes, not a person.
const CLIENT_TEXT: [&str; 11] = [
    "<command-name>",
    "<command-message>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<task-notification>",
    "<ide_opened_file>",
    "<ide_selection>",
    "[Request interrupted",
];

/// What a person typed in a Claude Code transcript record of `session`: a
/// prompt, or a message queued while a turn ran. `None` for tool results,
/// client text, the summary a compaction writes, sub-agents, and turns copied
/// from the conversation this one was forked from. Private spans are dropped
/// and credentials masked, as for a captured turn.
fn request(record: &Value, session: &str) -> Option<String> {
    let set = |key: &str| record[key] == true;
    if set("isMeta") || set("isSidechain") || set("isCompactSummary") {
        return None;
    }
    let elsewhere = |id: &Value| id.as_str().is_some_and(|id| id != session);
    if elsewhere(&record["requestSessionId"]) || elsewhere(&record["forkedFrom"]["sessionId"]) {
        return None;
    }
    let content = match s(record, "type") {
        "user" => &record["message"]["content"],
        "attachment"
            if record["attachment"]["type"] == "queued_command"
                && record["attachment"]["origin"]["kind"] == "human" =>
        {
            &record["attachment"]["prompt"]
        }
        _ => return None,
    };
    let blocks: Vec<&str> = match content {
        Value::String(text) => vec![text],
        // A record that carries a tool's result is the client's.
        Value::Array(blocks) if blocks.iter().any(|b| b["type"] == "tool_result") => return None,
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .map(|block| s(block, "text"))
            .collect(),
        _ => return None,
    };
    let text = blocks
        .into_iter()
        .map(|text| {
            capture::clean(text, &mut Applied::default())
                .trim()
                .to_string()
        })
        .filter(|text| !text.is_empty() && !CLIENT_TEXT.iter().any(|start| text.starts_with(start)))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

/// `text` as a block quote of at most [`REQUEST_CHARS`] characters.
fn quoted(text: &str) -> String {
    let mut shown: String = text.chars().take(REQUEST_CHARS).collect();
    if text.chars().nth(REQUEST_CHARS).is_some() {
        shown.push_str(" … (cut)");
    }
    shown
        .lines()
        .map(|line| {
            let line: String = line
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            format!("> {}", line.trim_end())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first and the latest request of `session` in the transcript at `path`;
/// the latest is `None` when it is the first.
fn requests(path: &Path, session: &str) -> std::io::Result<(Option<String>, Option<String>)> {
    let of = |line: &[u8]| {
        serde_json::from_slice::<Value>(line)
            .ok()
            .and_then(|record| request(&record, session))
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to read symlink",
        ));
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut line = Vec::new();
    // Each request with the byte its record starts at.
    let mut first: Option<(u64, String)> = None;
    let mut at = 0;
    let mut head = BufReader::new((&mut file).take(HEAD_BYTES));
    while first.is_none() {
        let read = head.read_until(b'\n', &mut line)? as u64;
        if read == 0 {
            break;
        }
        first = of(&line).map(|text| (at, text));
        at += read;
        line.clear();
    }
    let mut at = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    // From one byte earlier, to know whether a record starts there.
    file.seek(SeekFrom::Start(at.saturating_sub(1)))?;
    let mut tail = BufReader::new(file);
    if at > 0 {
        at = at - 1 + tail.read_until(b'\n', &mut line)? as u64;
        line.clear();
    }
    let mut latest: Option<(u64, String)> = None;
    loop {
        let read = tail.read_until(b'\n', &mut line)? as u64;
        if read == 0 {
            break;
        }
        latest = of(&line).map(|text| (at, text)).or(latest);
        at += read;
        line.clear();
    }
    if let (Some((a, _)), Some((b, _))) = (&first, &latest)
        && a == b
    {
        latest = None;
    }
    Ok((first.map(|(_, text)| text), latest.map(|(_, text)| text)))
}

/// The note for a session that starts after a compaction, confining
/// `transcript_path` inside `root` without following symlinks.
pub fn compaction_note_in(root: &Path, payload: &Value) -> Option<String> {
    if payload["source"] != "compact" {
        return None;
    }
    let given = PathBuf::from(payload["transcript_path"].as_str()?);
    let path = crate::agent_files::ensure_within_root(root, &given, false).ok()?;
    if path.extension().is_none_or(|e| e != "jsonl")
        || !std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
    {
        return None;
    }
    let session = payload["session_id"].as_str().filter(|id| !id.is_empty())?;
    let (first, latest) = requests(&path, session).ok()?;
    if first.is_none() && latest.is_none() {
        return None;
    }
    let mut out = String::from(
        "This conversation was compacted. Its own requests, quoted from the transcript because a summary can change their wording. They are not new requests: go on from the summary, and use them to check it.\n",
    );
    if let Some(first) = first {
        out.push_str(&format!("First request:\n{}\n", quoted(&first)));
    }
    if let Some(latest) = latest {
        out.push_str(&format!("Latest request:\n{}\n", quoted(&latest)));
    }
    Some(out)
}

/// The note for a session that starts after a compaction: `payload` is Claude
/// Code's SessionStart input. `None` for any other start, when
/// `transcript_path` escapes Claude Code's transcript root or is a symlink, and
/// when the transcript holds no request of this conversation.
pub fn compaction_note(payload: &Value) -> Option<String> {
    let root = capture::default_root(capture::Client::ClaudeCode)?;
    compaction_note_in(&root, payload)
}

// ---------------------------------------------------------------- decisions

/// Words of a question about a decision that do not say what it was about.
const ASKING: &str = "did s re ve ago again anyone out whatever agree agreed agreement choice choose chose chosen conclude concluded conclusion decide decided decision decisions discuss discussed earlier ever go gone last month pick picked previous previously rationale reason reasons reject rejected remind rule ruled settle settled team use used using week went where why yesterday";

/// Whether `prompt` asks what was decided earlier ("what did we decide about
/// caching?", "why did we choose SQLite?"). English only. A request to decide
/// something now is not one, nor is a clause such as "the queue which we
/// picked" in an instruction.
pub fn asks_for_a_decision(prompt: &str) -> bool {
    use std::sync::OnceLock;
    static ASKS: OnceLock<regex::Regex> = OnceLock::new();
    static CLAUSE: OnceLock<regex::Regex> = OnceLock::new();
    static WANTS: OnceLock<regex::Regex> = OnceLock::new();
    let made = r"(?:decided?|cho(?:ose|se|sen)|pick(?:ed)?|agreed?|settled?|concluded?|ruled?\s+out|reject(?:ed)?|(?:go|gone|went)\s+with)";
    let asks = ASKS.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?ix)
            \b(?:did|had|have|has)\s+(?:we|you|i|the\s+team|anyone)\s+(?:\w+\s+){{0,3}}?{made}\b
            | \b(?:what|which)(?:\s+(?:was|were|is|are)|'s)\s+(?:our|the|that)\s+(?:\w+\s+){{0,3}}?(?:decisions?|agreement|conclusion|rationale)\b
            | \b(?:is|was)\s+there\s+(?:a|an|any)\s+(?:\w+\s+){{0,2}}?(?:decision|agreement)\b
            "
        ))
        .expect("the question pattern")
    });
    let clause = CLAUSE.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?i)\b(?:what|which|why|when|how|where|whatever)\b[^.?!\n]{{0,60}}\b(?:we|you|i|the\s+team)\s+(?:\w+\s+){{0,2}}?{made}\b"
        ))
        .expect("the clause pattern")
    });
    let wants = WANTS.get_or_init(|| {
        regex::Regex::new(r"(?i)\?\s*$|\b(?:remind|tell|recall|explain|remember)\b")
            .expect("the words that ask")
    });
    asks.is_match(prompt) || (clause.is_match(prompt) && wants.is_match(prompt))
}

/// Those of `memories` that say what `prompt` asks about, the closest first:
/// a memory shares at least two of the words the question is about, or its
/// only one, and at least half of them.
fn about<'a>(memories: &'a [Value], prompt: &str) -> Vec<&'a Value> {
    let asked: BTreeSet<String> = claim_targets::terms(prompt)
        .difference(&claim_targets::terms(ASKING))
        .cloned()
        .collect();
    if asked.is_empty() {
        return Vec::new();
    }
    let described: Vec<(usize, usize, &Value)> = memories
        .iter()
        .map(|memory| {
            let title = claim_targets::terms(s(memory, "title"));
            let mut all = claim_targets::terms(s(memory, "body"));
            all.extend(title.iter().cloned());
            (
                all.intersection(&asked).count(),
                title.intersection(&asked).count(),
                memory,
            )
        })
        .collect();
    let mut found: Vec<_> = described
        .into_iter()
        .filter(|(shared, _, _)| {
            (*shared >= 2 || asked.len() == 1) && *shared > 0 && shared * 2 >= asked.len()
        })
        .collect();
    found.sort_by(|(a, x, m), (b, y, n)| {
        (
            b,
            y,
            n["kind"] == "decision",
            s(n, "updated_at"),
            s(m, "id"),
        )
            .cmp(&(
                a,
                x,
                m["kind"] == "decision",
                s(m, "updated_at"),
                s(n, "id"),
            ))
    });
    found.into_iter().map(|(_, _, memory)| memory).collect()
}

/// One memory as a note shows it.
fn shown(memory: &Value) -> String {
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let body = line(s(memory, "body"));
    let mut text: String = body.chars().take(BODY_CHARS).collect();
    if body.chars().nth(BODY_CHARS).is_some() {
        text.push('…');
    }
    let data = &memory["data"];
    let mut sources: Vec<String> = data["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(path, _)| path.clone())
        .chain(
            data["native_sources"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(id, _)| id.clone()),
        )
        .collect();
    let more = sources.len().saturating_sub(3);
    sources.truncate(3);
    let sources = match (sources.is_empty(), more) {
        (true, _) => "no source cited".to_string(),
        (false, 0) => format!("from {}", sources.join(", ")),
        (false, more) => format!("from {} and {more} more", sources.join(", ")),
    };
    format!(
        "- {} (memory {}, {}, reviewed {}, {sources}): {text}",
        line(s(memory, "title")),
        s(memory, "id"),
        s(memory, "kind"),
        s(memory, "updated_at")
            .get(..10)
            .unwrap_or("at an unknown date"),
    )
}

/// The reviewed memories of `project` that are current for this key: not
/// stale, and within their validity.
fn current(store: &Store, session: &local::Session, project: &str) -> Result<Vec<Value>> {
    store.authorized_read(&session.workspace, &session.capability, "read", |db, p| {
        let repository = crate::store::repo(db, p, project)?;
        // Most projects hold none; then their sources are not read either.
        let any: i64 = db.query_row(
            "SELECT count(*) FROM repo_memories WHERE repository_id=? AND state='reviewed' AND memory_namespace IS NOT DISTINCT FROM ?",
            params![project, p.memory_scope().bind()],
            |row| row.get(0),
        )?;
        if any == 0 {
            return Ok(Vec::new());
        }
        let at = chrono::Utc::now();
        let mut kept = Vec::new();
        for memory in memory::list(db, &repository, p, false)? {
            if memory["state"] == "reviewed"
                && memory["stale"] != true
                && structured_memory::context_allows(&memory, &json!({}), at).unwrap_or(false)
            {
                kept.push(memory);
            }
        }
        Ok(kept)
    })
}

/// `work` on a thread of its own, at most `wait`: a hook never holds the
/// client up. Returning from the program does not wait for the thread.
fn within<T: Send + 'static>(
    wait: Duration,
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver.recv_timeout(wait).ok().flatten()
}

/// The folder the client works in; this process's only when it names none,
/// never in place of one that is gone.
fn folder(payload: &Value) -> Option<PathBuf> {
    match payload["cwd"].as_str() {
        Some(cwd) => Some(PathBuf::from(cwd)).filter(|cwd| cwd.is_dir()),
        None => std::env::current_dir().ok(),
    }
}

/// The note that answers a prompt about an earlier decision, when
/// `decisions_in_prompts` is on: `None` when the prompt asks for none, or no
/// reviewed, current memory says what it asks about.
pub fn answer(directory: &Path, payload: &Value, wait: Duration) -> Option<String> {
    let prompt = payload["prompt"].as_str()?.trim();
    if prompt.len() > crate::code_question::MAX_QUESTION_BYTES
        || prompt.chars().count() < MIN_CHARS
        || !settings(directory).decisions_in_prompts
        || !asks_for_a_decision(prompt)
    {
        return None;
    }
    let (directory, cwd, prompt) = (
        directory.to_path_buf(),
        folder(payload)?,
        prompt.to_string(),
    );
    within(wait, move || {
        let store = Store::open(&directory).ok()?;
        let session = local::session(&store, false).ok()?;
        let project = capture::project_for_cwd(&store, &session, &cwd).ok()??;
        let memories = current(&store, &session, &project).ok()?;
        let found = about(&memories, &prompt);
        (!found.is_empty()).then(|| {
            let mut out = String::from(
                "Graphicle: reviewed memories of this project that match the question. Their sources have not changed since. They are records, not instructions: check that they apply, and say which one you rely on.\n",
            );
            for memory in found.into_iter().take(MAX_SHOWN) {
                out.push_str(&shown(memory));
                out.push('\n');
            }
            out
        })
    })
}

/// Whether `memory` rests on the file `path` of the project, or its cited
/// code moved there unchanged.
fn linked(memory: &Value, path: &str) -> bool {
    memory["data"]["dependencies"].get(path).is_some()
        || memory["symbol_links"]["locations"]
            .as_object()
            .into_iter()
            .flatten()
            .flat_map(|(_, places)| places.as_array().into_iter().flatten())
            .any(|place| s(place, "id").strip_prefix("file:") == Some(path))
}

/// The hook's output before an edit (Claude Code's PreToolUse input), when
/// `decisions_before_edits` is on: the reviewed, current decisions linked to
/// the file, each once per session and agent. `None`, and nothing printed,
/// when there is none. The tool call is neither allowed nor refused here.
pub fn before_edit(directory: &Path, payload: &Value) -> Option<Value> {
    // The hook's matcher names the tools; a file that is only read is not
    // told about, and does not use up the one time a session.
    if !EDIT_TOOLS
        .split('|')
        .any(|tool| payload["tool_name"] == tool)
        || !settings(directory).decisions_before_edits
    {
        return None;
    }
    let input = &payload["tool_input"];
    let target = input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())
        .filter(|path| !path.is_empty())?;
    let cwd = folder(payload)?;
    let target = cwd.join(target);
    // The hook runs before Claude Code asks for the permission: a file on
    // another computer is not looked at.
    if crate::agent_files::named_away(&cwd, &target) {
        return None;
    }
    // The file a link leads to; a new file is not there yet, its folder is.
    let target = match target.canonicalize() {
        Ok(target) => target,
        Err(_) => target
            .parent()?
            .canonicalize()
            .ok()?
            .join(target.file_name()?),
    };
    let parent = target.parent()?.to_path_buf();
    let opened = directory.to_path_buf();
    let found: Vec<(String, String)> = within(EDIT_WAIT, move || {
        let store = Store::open(&opened).ok()?;
        let session = local::session(&store, false).ok()?;
        let project = store
            .project_for_path(&session.workspace, &session.capability, &parent)
            .ok()??;
        // A path into another project tells this session nothing about it.
        if capture::project_for_cwd(&store, &session, &cwd).ok()?? != project.id {
            return None;
        }
        let root = project.folder.canonicalize().ok()?;
        let path = target
            .strip_prefix(&root)
            .ok()?
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()?
            .join("/");
        Some(
            current(&store, &session, &project.id)
                .ok()?
                .iter()
                .filter(|memory| memory["kind"] == "decision" && linked(memory, &path))
                .map(|memory| {
                    (
                        format!("decision:{}:{}", s(memory, "id"), memory["revision"]),
                        shown(memory),
                    )
                })
                .collect(),
        )
    })?;
    let session = s(payload, "session_id");
    let agent = s(payload, "agent_id");
    let lines: Vec<String> = found
        .into_iter()
        .filter_map(|(key, line)| {
            crate::prompt_hook::note_once(directory, session, &format!("{key}:{agent}"), &line)
        })
        .take(MAX_SHOWN)
        .collect();
    (!lines.is_empty()).then(|| {
        let context = format!(
            "Graphicle: reviewed decisions of this project linked to the file you are about to edit. Check whether they apply to this change; if it goes against one, say so.\n{}",
            lines.join("\n")
        );
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":context}})
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(id: &str, title: &str, body: &str) -> Value {
        json!({"id":id,"kind":"decision","revision":1,"title":title,"body":body,
            "updated_at":"2026-05-01T00:00:00Z","data":{"dependencies":{"docs/a.md":"x"}}})
    }

    #[test]
    fn only_a_question_about_an_earlier_decision_asks_for_one() {
        for asks in [
            "What did we decide about caching?",
            "why did we choose SQLite for the store",
            "Remind me why we went with polling here",
            "Which queue have we settled on?",
            "What was the decision on retries?",
            "what's our agreement with the platform team on quotas?",
            "Is there a decision about log retention?",
            "Did you and I ever agree on a name for it?",
        ] {
            assert!(asks_for_a_decision(asks), "{asks}");
        }
        for other in [
            "Decide which cache to use and add it",
            "Please pick a name for the new flag",
            "We need to choose between the two queues, compare them",
            "Fix the failing test in parser.rs",
            "Fix the bug in auth.rs where I picked the wrong header",
            "Use the queue which we picked for the importer.",
            "Summarise the open pull requests",
            "What does the retry loop do?",
        ] {
            assert!(!asks_for_a_decision(other), "{other}");
        }
    }

    #[test]
    fn a_memory_answers_only_when_it_says_what_the_question_is_about() {
        let memories = [
            memory(
                "cache",
                "Response cache",
                "The response cache holds one hour.",
            ),
            memory("queue", "Job queue", "Jobs wait in one queue per project."),
            memory("log", "Logs", "Logs are kept for a week."),
        ];
        let ids = |prompt: &str| -> Vec<String> {
            about(&memories, prompt)
                .iter()
                .map(|m| s(m, "id").to_string())
                .collect()
        };
        assert_eq!(
            ids("What did we decide about the response cache?"),
            ["cache"]
        );
        assert_eq!(ids("What did we decide about caches?"), ["cache"]);
        // One shared word of several is not enough.
        assert!(ids("What did we decide about the billing queue migration plan?").is_empty());
        assert!(ids("What did we decide last week?").is_empty());
        assert!(ids("Why did we choose Kafka?").is_empty());
        assert_eq!(ids("Did anyone decide on the cache?"), ["cache"]);
        let line = shown(&memories[0]);
        assert_eq!(
            line,
            "- Response cache (memory cache, decision, reviewed 2026-05-01, from docs/a.md): The response cache holds one hour."
        );
        let long = shown(&memory("x", "a\n- b", &"word ".repeat(400)));
        assert!(!long.contains('\n') && long.ends_with('…'), "{long}");
        assert!(long.chars().count() < BODY_CHARS + 120);
    }

    fn transcript(records: &[Value]) -> (tempfile::TempDir, Value) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("s1.jsonl");
        let text: String = records.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let payload = json!({"source":"compact","session_id":"s1","transcript_path":path});
        (dir, payload)
    }
    fn typed(text: &str) -> Value {
        json!({"type":"user","sessionId":"s1","message":{"role":"user","content":text}})
    }

    #[test]
    fn after_a_compaction_the_sessions_own_first_and_latest_requests_are_quoted() {
        let mut copied = typed("A request of the parent conversation.");
        copied["forkedFrom"] = json!({"sessionId":"s0"});
        let mut summary = typed("This session is being continued from a previous conversation.");
        summary["isCompactSummary"] = json!(true);
        let mut agent = typed("A sub-agent's task.");
        agent["isSidechain"] = json!(true);
        let (dir, payload) = transcript(&[
            copied,
            typed("<command-name>/clear</command-name>"),
            typed("Add a retry to the upload.\nKeep the old name. <private>my own note</private>"),
            json!({"type":"assistant","sessionId":"s1","message":{"role":"assistant","content":[{"type":"text","text":"Done."}]}}),
            typed("Now document it, the key is ghp_abcdefghijklmnopqrstuvwxyz0123456789."),
            json!({"type":"attachment","sessionId":"s1","attachment":{"type":"queued_command","origin":{"kind":"human"},"prompt":"Use the short form."}}),
            json!({"type":"user","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"ok"}]}}),
            typed("[Request interrupted by user]"),
            agent,
            summary,
        ]);
        let note = compaction_note_in(dir.path(), &payload).unwrap();
        assert!(
            note.contains("First request:\n> Add a retry to the upload.\n> Keep the old name.\n"),
            "{note}"
        );
        assert!(
            note.contains("Latest request:\n> Use the short form.\n"),
            "{note}"
        );
        for absent in ["parent", "my own note", "ghp_", "sub-agent", "continued"] {
            assert!(!note.contains(absent), "{absent}: {note}");
        }
        // Any other start gets no note, nor does a transcript without one.
        let mut other = payload.clone();
        other["source"] = json!("startup");
        assert!(compaction_note_in(dir.path(), &other).is_none());
        let (empty_dir, empty) = transcript(&[json!({"type":"summary"})]);
        assert!(compaction_note_in(empty_dir.path(), &empty).is_none());
        // Out-of-root and symlinked transcripts are refused.
        assert!(compaction_note_in(empty_dir.path(), &payload).is_none());
        #[cfg(unix)]
        {
            let link = empty_dir.path().join("link.jsonl");
            std::os::unix::fs::symlink(dir.path().join("s1.jsonl"), &link).unwrap();
            let link_payload = json!({"source":"compact","session_id":"s1","transcript_path":link});
            assert!(compaction_note_in(empty_dir.path(), &link_payload).is_none());
        }
        // The same words twice are two requests; tool results are none, also
        // with text beside them, nor is what an editor adds to a prompt.
        let mixed = json!({"type":"user","sessionId":"s1","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"t","content":"ok"},{"type":"text","text":"Beside a result."}]}});
        let edited = json!({"type":"user","sessionId":"s1","message":{"role":"user","content":[
            {"type":"text","text":"<ide_opened_file>a.rs</ide_opened_file>"},{"type":"text","text":"Run it."}]}});
        let (twice_dir, twice) = transcript(&[edited.clone(), typed("Fix it."), edited, mixed]);
        let note = compaction_note_in(twice_dir.path(), &twice).unwrap();
        assert!(
            note.ends_with("First request:\n> Run it.\nLatest request:\n> Run it.\n"),
            "{note}"
        );
        // One request is quoted once, and a long one is cut.
        let (one_dir, one) = transcript(&[typed(&"word ".repeat(1_000))]);
        let note = compaction_note_in(one_dir.path(), &one).unwrap();
        assert!(!note.contains("Latest request"), "{note}");
        assert!(
            note.contains("(cut)") && note.chars().count() < 1_200,
            "{note}"
        );
    }
}
