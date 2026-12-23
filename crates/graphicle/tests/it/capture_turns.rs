//! What counts as a captured turn, and how a turn is named: rows no person
//! typed start none, a message typed while a turn runs does, a forked
//! session's copies are stored once, ids do not depend on a turn's place, and
//! turns stored by earlier releases move to their lasting ids without losing
//! a citation.
use graphicle_runtime::{
    capture::{self, Client},
    local,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const A: &str = "aaaaaaaa-1111-4222-8333-444455556666";
const B: &str = "bbbbbbbb-1111-4222-8333-444455556666";
const C: &str = "cccccccc-1111-4222-8333-444455556666";

struct Fixture {
    dir: TempDir,
    store: Store,
    session: local::Session,
    root: String,
    repo: String,
}

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store")).unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("README.md"), "A small service.\n").unwrap();
        let mut session = local::session(&store, true).unwrap();
        local::sync(&store, &mut session, &root, None).unwrap();
        let repo = session.project.clone().unwrap();
        Self {
            dir,
            store,
            session,
            root: root.to_string_lossy().into_owned(),
            repo,
        }
    }
    fn ws(&self) -> &str {
        &self.session.workspace
    }
    fn key(&self) -> &str {
        &self.session.capability
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repo);
        args
    }
    fn capture(&self, client: Client, transcript: &str) -> Value {
        self.store
            .capture_transcript(self.ws(), self.key(), &self.repo, client, transcript)
            .unwrap()
    }
    fn connector(&self) -> String {
        self.store
            .agent_connector(self.ws(), self.key(), &self.repo)
            .unwrap()
            .0
    }
    /// `(id, content)` of every stored turn, in id order.
    fn turns(&self) -> Vec<(String, String)> {
        let db = self.store.connect().unwrap();
        let mut statement = db
            .prepare("SELECT id,content FROM am_connector_docs ORDER BY id")
            .unwrap();
        statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
    /// The turns' texts, sorted.
    fn texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self.turns().into_iter().map(|(_, text)| text).collect();
        texts.sort();
        texts
    }
    fn id_of(&self, needle: &str) -> String {
        let found: Vec<String> = self
            .turns()
            .into_iter()
            .filter(|(_, text)| text.contains(needle))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(found.len(), 1, "{needle}: {found:?}");
        found[0].clone()
    }
    fn source(&self, document: &str) -> String {
        format!("connector:{}:{document}", self.connector())
    }
    fn forget(&self, client: &str, session: &str) -> Value {
        self.store
            .forget_session(
                self.ws(),
                self.key(),
                &self.args(json!({"client":client,"session_id":session})),
            )
            .unwrap()
    }
    /// A turn as the releases up to 0.1.28 stored it.
    fn released(&self, id: &str, at: Option<&str>, text: &str) {
        let (rest, number) = id.rsplit_once(':').unwrap();
        let (client, session) = rest.split_once(':').unwrap();
        let prompt = text.lines().next().unwrap().trim_start_matches("user: ");
        self.store
            .import_documents(
                self.ws(),
                self.key(),
                &self.args(json!({"connector_id":self.connector(),"mode":"delta","documents":[{
                    "id":id,"title":format!("{client} session · turn {number} · {prompt}"),
                    "content":text,"source_timestamp":at,
                    "metadata":{"client":client,"session_id":session,"turn":number.parse::<u64>().unwrap(),
                        "cwd":self.root,"git_branch":null,"files_touched":[],"tools":[],"exit_codes":[],
                        "capture_policy":capture::capture_policy(&capture::Applied::default())}}]})),
            )
            .unwrap();
    }
    /// A reviewed memory that quotes a stored turn.
    fn note(&self, title: &str, document: &str, quote: &str) -> String {
        let note = self
            .store
            .note(
                self.ws(),
                self.key(),
                &self.args(json!({"kind":"decision","title":title,"body":title,
                    "evidence":[{"id":self.source(document),"quote":quote}]})),
            )
            .unwrap();
        s(&note, "id").to_string()
    }
    fn memory(&self, id: &str) -> Value {
        self.store
            .project_read(self.ws(), self.key(), "memories", &self.args(json!({})))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|m| s(m, "id") == id)
            .unwrap_or_else(|| panic!("memory {id} is gone"))
            .clone()
    }
    /// Tables, except the program's own logs, with a value that holds `needle`.
    fn holding(&self, needle: &str) -> Vec<String> {
        let db = self.store.connect().unwrap();
        let sql = if db.engine() == graphicle_runtime::db::Engine::Sqlite {
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'repo_search%'"
        } else {
            "SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema() AND table_type='BASE TABLE'"
        };
        let mut statement = db.prepare(sql).unwrap();
        let tables: Vec<String> = statement
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut found = Vec::new();
        for table in tables {
            for column in graphicle_runtime::store::table_info(&db, &table).unwrap() {
                let column = s(&column, "name").to_string();
                let sql = format!(
                    "SELECT count(*) FROM \"{table}\" WHERE instr(coalesce(CAST(\"{column}\" AS TEXT),''),?)>0"
                );
                let n: i64 = db.query_row(&sql, [needle], |r| r.get(0)).unwrap_or(0);
                if n > 0 {
                    found.push(format!("{table}.{column}"));
                }
            }
        }
        found
    }
    fn import_cli(&self, client: &str, path: &std::path::Path, more: &[&str]) -> Value {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        command
            .arg("--data-dir")
            .arg(self.store.directory.as_path())
            .args(["sessions", "import", "--client", client, "--path"])
            .arg(path)
            .args(more)
            .stdin(Stdio::null());
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

fn at(minute: usize) -> String {
    format!("2026-10-05T10:{minute:02}:00Z")
}

/// A Claude Code row: `n` gives its time and its ids.
fn row(session: &str, n: usize, kind: &str, message: Value) -> Value {
    json!({"type":kind,"sessionId":session,"uuid":format!("{session}-{n}"),"promptId":format!("prompt-{n}"),
        "timestamp":at(n),"message":message})
}

fn asks(session: &str, n: usize, text: &str) -> Value {
    row(session, n, "user", json!({"role":"user","content":text}))
}

fn says(session: &str, n: usize, text: &str) -> Value {
    row(
        session,
        n,
        "assistant",
        json!({"role":"assistant","content":[{"type":"text","text":text}]}),
    )
}

fn calls(session: &str, n: usize, id: &str, tool: &str) -> Value {
    row(
        session,
        n,
        "assistant",
        json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":tool,"input":{"q":"region"}}]}),
    )
}

fn returns(session: &str, n: usize, id: &str, text: &str) -> Value {
    row(
        session,
        n,
        "user",
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":text}]}),
    )
}

/// A raw API row: a role and a text, no id and no time.
fn api(session: &str, role: &str, text: &str) -> Value {
    json!({"type":"api-request-blob","sessionId":session,"message":{"role":role,"content":[{"type":"text","text":text}]}})
}

fn summary(session: &str, n: usize) -> Value {
    let mut row = asks(
        session,
        n,
        "This session is being continued from an earlier conversation. The region was moved.",
    );
    row["isCompactSummary"] = json!(true);
    row
}

fn queued(session: &str, n: usize, kind: &str, text: &str) -> Value {
    json!({"type":"attachment","sessionId":session,"uuid":format!("{session}-{n}"),"timestamp":at(n),
        "attachment":{"type":"queued_command","source_uuid":format!("queued-{n}"),"origin":{"kind":kind},
            "commandMode":"prompt","prompt":[{"type":"text","text":text}]}})
}

/// `rows` of `from` as Claude Code copies them into a fork.
fn forked(rows: &[Value], from: &str, to: &str) -> Vec<Value> {
    rows.iter()
        .enumerate()
        .map(|(n, row)| {
            let mut copy = row.clone();
            copy["forkedFrom"] = json!({"sessionId":from,"messageUuid":row["uuid"]});
            copy["sessionId"] = json!(to);
            copy["uuid"] = json!(format!("{to}-copy-{n}"));
            copy
        })
        .collect()
}

fn prompts(client: Client, transcript: &str) -> Vec<String> {
    let parsed = capture::parse(client, transcript).unwrap();
    parsed.turns.iter().map(|t| t.prompt.clone()).collect()
}

/// Rows of the file that no person typed start no turn, and what answered
/// the person after them stays in the person's turn.
#[test]
fn rows_no_person_typed_start_no_turn() {
    let transcript = lines(&[
        asks(A, 1, "Move the region"),
        api(A, "user", "Move the region"),
        says(A, 2, "Moving it."),
        summary(A, 3),
        says(A, 4, "The region is moved."),
        asks(A, 5, "Now the CDN"),
        row(
            A,
            6,
            "user",
            json!({"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}),
        ),
        asks(
            A,
            7,
            "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>",
        ),
        asks(
            A,
            8,
            "<local-command-stdout>Set model to large</local-command-stdout>",
        ),
        asks(
            A,
            9,
            "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>the CDN change</command-args>",
        ),
        says(A, 10, "The CDN change is fine."),
        asks(A, 11, "Why does it print [Request interrupted by user]?"),
        says(A, 12, "Because you stopped it."),
    ]);
    let parsed = capture::parse(Client::ClaudeCode, &transcript).unwrap();
    let texts: Vec<&str> = parsed.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "user: Move the region\nassistant: Moving it.\nassistant: The region is moved.",
            "user: Now the CDN",
            "user: /review the CDN change\nassistant: The CDN change is fine.",
            "user: Why does it print [Request interrupted by user]?\nassistant: Because you stopped it.",
        ]
    );
}

/// A prompt the person stopped is a turn when nothing follows the notice.
#[test]
fn an_interrupted_prompt_is_complete() {
    let transcript = lines(&[
        asks(A, 1, "Move the region"),
        calls(A, 2, "t1", "Bash"),
        asks(A, 3, "[Request interrupted by user]"),
    ]);
    assert_eq!(
        prompts(Client::ClaudeCode, &transcript),
        ["Move the region"]
    );
}

/// Text that quotes such rows is still the person's.
#[test]
fn a_person_who_quotes_a_notice_is_heard() {
    let said = [
        "[Request interrupted by user] is what I see",
        "<command-name>/model</command-name> does nothing here",
        "Look: <local-command-stdout>x</local-command-stdout>",
        "<bash-input>ls</bash-input>",
        "<bash-stdout>ok</bash-stdout>\nWhy did it still print this?\n<bash-stderr>warn</bash-stderr>",
    ];
    let mut rows = Vec::new();
    for (n, text) in said.iter().enumerate() {
        rows.push(asks(A, 2 * n + 1, text));
        rows.push(says(A, 2 * n + 2, "Yes."));
    }
    let mut typed = asks(A, 20, "[Request interrupted by user]");
    typed["origin"] = json!({"kind":"human"});
    rows.push(typed);
    rows.push(says(A, 21, "Yes."));
    assert_eq!(prompts(Client::ClaudeCode, &lines(&rows)).len(), 6);
}

/// A slash command the model answers after a compaction is a turn, and
/// `/compact` itself is none; markup the client did not get from a person is
/// no command.
#[test]
fn a_command_is_told_by_what_answered_it() {
    let command = |n: usize, name: &str| {
        asks(
            A,
            n,
            &format!("<command-name>{name}</command-name>\n<command-args></command-args>"),
        )
    };
    let mut notice = command(8, "/status");
    notice["origin"] = json!({"kind":"task-notification"});
    let transcript = lines(&[
        asks(A, 1, "Move the region"),
        says(A, 2, "Moving it."),
        command(3, "/compact"),
        summary(A, 4),
        says(A, 5, "It is moved."),
        command(6, "/review"),
        summary(A, 7),
        says(A, 9, "The change is fine."),
        notice,
        says(A, 10, "Noted."),
    ]);
    let parsed = capture::parse(Client::ClaudeCode, &transcript).unwrap();
    let texts: Vec<&str> = parsed.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "user: Move the region\nassistant: Moving it.\nassistant: It is moved.",
            "user: /review\nassistant: The change is fine.\nassistant: Noted.",
        ]
    );
}

/// A message typed while a turn runs is a turn; other queued rows are not.
/// The tool's reply that arrives after it stays with the call.
#[test]
fn a_message_typed_while_a_turn_runs_is_a_turn() {
    let transcript = lines(&[
        asks(A, 1, "Move the region"),
        calls(A, 2, "t1", "Bash"),
        queued(A, 3, "human", "Also keep the old bucket"),
        queued(
            A,
            4,
            "task-notification",
            "<task-notification>done</task-notification>",
        ),
        queued(A, 5, "peer", "Message of another agent"),
        returns(A, 6, "t1", "moved"),
        says(A, 7, "Both are done."),
    ]);
    let parsed = capture::parse(Client::ClaudeCode, &transcript).unwrap();
    let texts: Vec<&str> = parsed.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "user: Move the region\ntool Bash: {\"q\":\"region\"}\ntool Bash output: moved",
            "user: Also keep the old bucket\nassistant: Both are done.",
        ]
    );
}

/// A prompt that is private in full takes its whole turn with it.
#[test]
fn a_private_prompt_drops_its_whole_turn() {
    let claude = lines(&[
        asks(A, 1, "First question"),
        says(A, 2, "First answer."),
        asks(A, 3, "<private>Hidden question</private>"),
        calls(A, 4, "t1", "Bash"),
        returns(A, 5, "t1", "hidden output"),
        summary(A, 6),
        says(A, 7, "The hidden answer."),
        asks(A, 8, "Second question"),
        says(A, 9, "Second answer."),
    ]);
    let said = |role: &str, text: &str| json!({"type":"response_item","payload":{"type":"message","role":role,"content":text}});
    let codex = lines(&[
        json!({"type":"session_meta","payload":{"id":A}}),
        said("user", "First question"),
        said("assistant", "First answer."),
        said("user", "<private>Hidden question</private>"),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"hidden output"}}),
        said("assistant", "The hidden answer."),
        said("user", "Second question"),
        said("assistant", "Second answer."),
    ]);
    for (client, transcript) in [(Client::ClaudeCode, claude), (Client::Codex, codex)] {
        let parsed = capture::parse(client, &transcript).unwrap();
        let texts: Vec<&str> = parsed.turns.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "user: First question\nassistant: First answer.",
                "user: Second question\nassistant: Second answer.",
            ],
            "{client:?}"
        );
    }
}

/// Nothing of a private turn comes out through what happens meanwhile: a
/// slash command, a message typed while it runs, a reply that comes late.
#[test]
fn a_private_turn_stays_private_whatever_comes_between() {
    let transcript = lines(&[
        asks(A, 1, "First question"),
        says(A, 2, "First answer."),
        asks(A, 3, "<private>Hidden question</private>"),
        asks(
            A,
            4,
            "<command-name>/cost</command-name>\n<command-message>cost</command-message>\n<command-args></command-args>",
        ),
        asks(
            A,
            5,
            "<local-command-stdout>1 dollar</local-command-stdout>",
        ),
        calls(A, 6, "t1", "Bash"),
        queued(A, 7, "human", "Keep the bucket"),
        returns(A, 8, "t1", "hidden output"),
        says(A, 9, "The hidden answer."),
        asks(A, 10, "Second question"),
        says(A, 11, "Second answer."),
    ]);
    let parsed = capture::parse(Client::ClaudeCode, &transcript).unwrap();
    let texts: Vec<&str> = parsed.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "user: First question\nassistant: First answer.",
            "user: Keep the bucket",
            "user: Second question\nassistant: Second answer.",
        ]
    );
}

/// What Graphicle's own memory tools returned is in the store already.
#[test]
fn replies_of_our_own_memory_tools_are_not_stored_again() {
    let codex_call = |id: &str, namespace: Option<&str>, name: &str| json!({"type":"response_item","payload":{"type":"function_call","call_id":id,"namespace":namespace,"name":name,"arguments":"{}"}});
    let codex_reply = |id: &str, text: &str| json!({"type":"response_item","payload":{"type":"function_call_output","call_id":id,"output":text}});
    let claude = lines(&[
        asks(A, 1, "What did we decide?"),
        calls(A, 2, "t1", "mcp__graphicle__recall_project"),
        returns(A, 3, "t1", "an old turn, word for word"),
        calls(A, 4, "t2", "mcp__graphicle__query_graph"),
        returns(A, 5, "t2", "src/region.rs:10"),
        calls(A, 6, "t3", "recall_project"),
        returns(A, 7, "t3", "another program's"),
        says(A, 8, "The region is west."),
    ]);
    let codex = lines(&[
        json!({"type":"session_meta","payload":{"id":A}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":"What did we decide?"}}),
        codex_call("t1", Some("mcp__graphicle"), "recall_project"),
        codex_reply("t1", "an old turn, word for word"),
        codex_call("t2", Some("mcp__graphicle"), "query_graph"),
        codex_reply("t2", "src/region.rs:10"),
        codex_call("t3", None, "recall_project"),
        codex_reply("t3", "another program's"),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"The region is west."}}),
    ]);
    for (client, transcript) in [(Client::ClaudeCode, claude), (Client::Codex, codex)] {
        let parsed = capture::parse(client, &transcript).unwrap();
        let text = &parsed.turns[0].text;
        assert!(!text.contains("an old turn"), "{client:?}: {text}");
        for kept in [
            "src/region.rs:10",
            "another program's",
            "The region is west.",
        ] {
            assert!(text.contains(kept), "{client:?}: {text}");
        }
    }
}

/// Codex: the instructions of `AGENTS.md` are not a prompt, and a thread it
/// started itself holds none.
#[test]
fn codex_instructions_and_helper_threads_are_not_prompts() {
    let said = |role: &str, blocks: &[&str]| {
        let blocks: Vec<Value> = blocks
            .iter()
            .map(|t| json!({"type":"input_text","text":t}))
            .collect();
        json!({"type":"response_item","payload":{"type":"message","role":role,"content":blocks}})
    };
    const RULES: &str =
        "# AGENTS.md instructions for /w/app\n\n<INSTRUCTIONS>\nUse tabs.\n</INSTRUCTIONS>";
    let rollout = |source: Value| {
        lines(&[
            json!({"type":"session_meta","payload":{"id":A,"source":source}}),
            said(
                "user",
                &[
                    RULES,
                    "<environment_context>\n  <cwd>/w/app</cwd>\n</environment_context>",
                ],
            ),
            said("user", &["Move the region"]),
            said("assistant", &["Moved."]),
            said("user", &[RULES, "Now the CDN"]),
            said("assistant", &["Done."]),
            said("user", &["# AGENTS.md instructions are ignored, why?"]),
            said("assistant", &["They are read once."]),
        ])
    };
    assert_eq!(
        prompts(Client::Codex, &rollout(json!("vscode"))),
        [
            "Move the region",
            "Now the CDN",
            "# AGENTS.md instructions are ignored, why?"
        ]
    );
    let helper = rollout(json!({"subagent":{"thread_spawn":{"parent_thread_id":B}}}));
    assert!(prompts(Client::Codex, &helper).is_empty());
}

/// Sub-agent files and helper threads do not use up `--limit`.
#[test]
fn helper_files_do_not_use_up_the_import_limit() {
    let f = Fixture::new();
    let folder = f.dir.path().join("claude/project");
    let agents = folder.join(A).join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    let cwd = |mut row: Value| {
        row["cwd"] = json!(f.root);
        row
    };
    let session = [cwd(asks(A, 1, "Move the region")), says(A, 2, "Moved.")];
    std::fs::write(folder.join(format!("{A}.jsonl")), lines(&session)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let mut agent = session.clone();
    for row in &mut agent {
        row["isSidechain"] = json!(true);
    }
    for n in 0..3 {
        std::fs::write(agents.join(format!("agent-{n}.jsonl")), lines(&agent)).unwrap();
    }
    let report = f.import_cli("claude-code", &folder, &["--limit", "1"]);
    assert_eq!(report["turns_imported"], 1, "{report:#}");

    let folder = f.dir.path().join("codex");
    std::fs::create_dir_all(&folder).unwrap();
    let rollout = |id: &str, source: Value| {
        lines(&[
            json!({"type":"session_meta","payload":{"id":id,"cwd":f.root,"source":source}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Move the CDN"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"Moved."}}),
        ])
    };
    std::fs::write(folder.join("rollout-a.jsonl"), rollout(A, json!("cli"))).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(
        folder.join("rollout-b.jsonl"),
        rollout(B, json!({"subagent":"review"})),
    )
    .unwrap();
    let report = f.import_cli("codex", &folder, &["--limit", "1"]);
    assert_eq!(report["turns_imported"], 1, "{report:#}");
    assert!(f.id_of("CDN").contains(A));
}

/// Codex compresses older rollouts: they are read too, a helper thread's
/// without counting, and only up to the transcript limit once decompressed.
#[test]
fn compressed_codex_rollouts_are_captured() {
    let f = Fixture::new();
    let folder = f.dir.path().join("codex/2026/10/05");
    std::fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, id: &str, source: Value, answer: &str| {
        let rollout = lines(&[
            json!({"type":"session_meta","payload":{"id":id,"cwd":f.root,"source":source}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Move the CDN"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":answer}}),
        ]);
        let bytes = zstd::stream::encode_all(rollout.as_bytes(), 3).unwrap();
        std::fs::write(folder.join(name), bytes).unwrap();
    };
    write("rollout-a.jsonl.zst", A, json!("cli"), "Moved.");
    write(
        "rollout-b.jsonl.zst",
        B,
        json!({"subagent":"review"}),
        "Moved.",
    );
    std::fs::write(folder.join("notes.zst"), "not a rollout").unwrap();
    let report = f.import_cli("codex", &f.dir.path().join("codex"), &[]);
    assert_eq!(
        (&report["transcripts"], &report["turns_imported"]),
        (&json!(1), &json!(1)),
        "{report:#}"
    );
    assert_eq!(f.texts(), ["user: Move the CDN\nassistant: Moved."]);

    // Small on disk, over the limit once read.
    write("rollout-c.jsonl.zst", C, json!("cli"), &"x".repeat(3 << 20));
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    let output = command
        .env("GRAPHICLE_MAX_TRANSCRIPT_BYTES", "2MiB")
        .arg("--data-dir")
        .arg(f.store.directory.as_path())
        .args(["sessions", "import", "--client", "codex", "--path"])
        .arg(f.dir.path().join("codex"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["failed"], 1, "{report:#}");
    assert!(
        s(&report["errors"][0], "error").contains("exceeds"),
        "{report:#}"
    );
    assert_eq!(f.turns().len(), 1);
}

fn parent() -> Vec<Value> {
    vec![
        asks(A, 1, "Move the region"),
        says(A, 2, "The region is moved to the west."),
        asks(A, 3, "Rename the bucket"),
        says(A, 4, "The bucket is renamed."),
    ]
}

/// The parent's rows, copied, and the fork's own.
fn fork() -> Vec<Value> {
    let mut rows = forked(&parent(), A, B);
    rows.push(asks(B, 11, "Try the CDN instead"));
    rows.push(says(B, 12, "The CDN serves it."));
    rows
}

/// A fork's copies are stored once, under the session they were typed in,
/// whichever session is captured first; the fork's own turns are its own.
#[test]
fn a_forks_copies_are_stored_once() {
    for fork_first in [false, true] {
        let f = Fixture::new();
        let mut transcripts = [lines(&parent()), lines(&fork())];
        if fork_first {
            transcripts.reverse();
        }
        for transcript in transcripts.iter().chain(&transcripts) {
            f.capture(Client::ClaudeCode, transcript);
        }
        let turns = f.turns();
        assert_eq!(turns.len(), 3, "fork first: {fork_first}: {turns:#?}");
        for (id, text) in &turns {
            let session = if text.contains("CDN") { B } else { A };
            assert!(
                id.starts_with(&format!("claude-code:{session}:")),
                "{id}: {text}"
            );
        }
        // The copies of a forgotten session do not come back with its fork.
        f.forget("claude-code", A);
        f.capture(Client::ClaudeCode, &lines(&fork()));
        assert_eq!(
            f.texts(),
            ["user: Try the CDN instead\nassistant: The CDN serves it."]
        );
    }
}

/// A fork of a fork, captured in every order: each turn once.
#[test]
fn a_chain_of_forks_stores_each_turn_once() {
    let mut last = forked(&fork(), B, C);
    last.push(asks(C, 21, "And the logs"));
    last.push(says(C, 22, "They follow."));
    let all = [lines(&parent()), lines(&fork()), lines(&last)];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let f = Fixture::new();
        for turn in order {
            f.capture(Client::ClaudeCode, &all[turn]);
        }
        let turns = f.turns();
        assert_eq!(turns.len(), 4, "{order:?}: {turns:#?}");
        for (needle, session) in [("west", A), ("renamed", A), ("CDN", B), ("logs", C)] {
            let id = f.id_of(needle);
            assert!(id.contains(session), "{order:?} {needle}: {id}");
        }
    }
}

/// A fork made in the middle of a turn goes on in its own way: both are kept.
#[test]
fn a_turn_the_fork_went_on_inside_is_kept_in_both() {
    for fork_first in [false, true] {
        let f = Fixture::new();
        let mut fork = forked(&parent()[..3], A, B);
        fork.push(says(B, 9, "The fork keeps the bucket."));
        let mut transcripts = [lines(&parent()), lines(&fork)];
        if fork_first {
            transcripts.reverse();
        }
        for transcript in &transcripts {
            f.capture(Client::ClaudeCode, transcript);
        }
        assert_eq!(
            f.texts(),
            [
                "user: Move the region\nassistant: The region is moved to the west.",
                "user: Rename the bucket\nassistant: The bucket is renamed.",
                "user: Rename the bucket\nassistant: The fork keeps the bucket.",
            ],
            "fork first: {fork_first}"
        );
        assert!(f.id_of("keeps the bucket").contains(B));
    }
}

/// Some Claude Code versions mark only the copied replies of a fork, with the
/// session they were made for.
#[test]
fn a_fork_marked_only_on_its_replies_is_told_too() {
    let mut copy = forked(&parent(), A, B);
    for row in &mut copy {
        row.as_object_mut().unwrap().remove("forkedFrom");
        if row["type"] == "assistant" {
            row["requestSessionId"] = json!(A);
        }
    }
    copy.push(asks(B, 11, "Try the CDN instead"));
    copy.push(says(B, 12, "The CDN serves it."));
    for transcripts in [
        [lines(&parent()), lines(&copy)],
        [lines(&copy), lines(&parent())],
    ] {
        let f = Fixture::new();
        for transcript in &transcripts {
            f.capture(Client::ClaudeCode, transcript);
        }
        assert_eq!(f.turns().len(), 3, "{:#?}", f.turns());
        assert!(f.id_of("west").contains(A) && f.id_of("renamed").contains(A));
        assert!(f.id_of("CDN").contains(B));
    }
}

/// A long turn that went through compactions keeps what each part of it had
/// room for when the parts were turns of their own.
#[test]
fn a_turn_with_a_compaction_has_room_for_both_parts() {
    let long = |end: &str| format!("{} {end}", "word ".repeat(80 * 1024));
    let transcript = lines(&[
        asks(A, 1, "Move the region"),
        says(A, 2, &long("first end")),
        summary(A, 3),
        says(A, 4, &long("second end")),
    ]);
    let parsed = capture::parse(Client::ClaudeCode, &transcript).unwrap();
    let text = &parsed.turns[0].text;
    assert!(text.contains("first end") && text.ends_with("second end"));
}

/// Codex copies a parent's records into a fork under the fork's own time and
/// keeps their ids.
#[test]
fn a_codex_forks_copies_are_stored_once() {
    let said = |time: &str, id: &str, role: &str, text: &str| {
        json!({"type":"response_item","timestamp":time,"payload":{"type":"message","id":id,"role":role,
            "content":[{"type":"input_text","text":text}]}})
    };
    let parent = lines(&[
        json!({"type":"session_meta","timestamp":at(0),"payload":{"id":A,"timestamp":at(0)}}),
        said(&at(1), "m1", "user", "Move the region"),
        said(&at(2), "m2", "assistant", "The region is moved."),
    ]);
    let fork = lines(&[
        json!({"type":"session_meta","timestamp":at(30),"payload":{"id":B,"timestamp":at(30),"forked_from_id":A}}),
        said(&at(30), "m1", "user", "Move the region"),
        said(&at(30), "m2", "assistant", "The region is moved."),
        said(&at(31), "m3", "user", "Try the CDN"),
        said(&at(32), "m4", "assistant", "Done."),
    ]);
    for transcripts in [[&parent, &fork], [&fork, &parent]] {
        let f = Fixture::new();
        for transcript in transcripts {
            f.capture(Client::Codex, transcript);
        }
        assert_eq!(f.turns().len(), 2, "{:#?}", f.turns());
        assert!(f.id_of("region").contains(A));
        assert!(f.id_of("CDN").contains(B));
    }
}

/// A turn's id comes from the client's record, not from its place: rows
/// before it that count differently do not move it, and the timeline keeps
/// the session's order.
#[test]
fn a_turns_id_does_not_depend_on_its_place() {
    let f = Fixture::new();
    let full = lines(&parent());
    let without_first = lines(&parent()[2..]);
    f.capture(Client::ClaudeCode, &without_first);
    let id = f.id_of("renamed");
    f.capture(Client::ClaudeCode, &full);
    assert_eq!(f.turns().len(), 2, "{:#?}", f.turns());
    assert_eq!(f.id_of("renamed"), id);
    assert!(
        !id.contains("prompt-3"),
        "the client's id is not stored: {id}"
    );
    let timeline = f
        .store
        .session_timeline(f.ws(), f.key(), &f.args(json!({"before":5})))
        .unwrap();
    let sources: Vec<&str> = timeline["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| s(t, "source_id"))
        .collect();
    assert_eq!(sources, [f.source(&f.id_of("west")), f.source(&id)]);
}

/// The transcript of the upgrade tests: a session with every kind of row the
/// releases took for a prompt.
fn mixed() -> Vec<Value> {
    vec![
        asks(A, 1, "Move the region"),
        api(A, "user", "Move the region"),
        says(A, 2, "The region is moved to the west."),
        summary(A, 3),
        says(A, 4, "The old region is empty now."),
        asks(A, 5, "Rename the bucket"),
        says(A, 6, "The bucket is renamed."),
    ]
}

/// The same session as the releases up to 0.1.28 stored it, with a turn the
/// transcript no longer holds.
fn store_mixed(f: &Fixture) {
    let id = |n: usize| format!("claude-code:{A}:{n:04}");
    let summary =
        "This session is being continued from an earlier conversation. The region was moved.";
    f.released(&id(1), Some(&at(1)), "user: Move the region");
    f.released(
        &id(2),
        None,
        "user: Move the region\nassistant: The region is moved to the west.",
    );
    f.released(
        &id(3),
        Some(&at(3)),
        &format!("user: {summary}\nassistant: The old region is empty now."),
    );
    f.released(
        &id(4),
        Some(&at(5)),
        "user: Rename the bucket\nassistant: The bucket is renamed.",
    );
    f.released(
        &id(9),
        Some(&at(40)),
        "user: A question that was rewound\nassistant: Its answer.",
    );
}

/// Stored turns move to their lasting ids: what cites them follows and stays
/// current, rows that are no turns go once their text is stored in the turn
/// they belong to, a turn the transcript no longer holds stays, a backup is
/// taken first, and a second run changes nothing.
#[test]
fn stored_turns_move_to_their_lasting_ids() {
    let f = Fixture::new();
    store_mixed(&f);
    let old = |n: usize| format!("claude-code:{A}:{n:04}");
    let region = f.note(
        "The region is west",
        &old(2),
        "The region is moved to the west.",
    );
    let empty = f.note(
        "The old region is empty",
        &old(3),
        "The old region is empty now.",
    );
    let bucket = f.note(
        "The bucket has a new name",
        &old(4),
        "The bucket is renamed.",
    );
    let rewound = f.note("Rewound", &old(9), "Its answer.");
    let done = f.capture(Client::ClaudeCode, &lines(&mixed()));
    assert_eq!(
        (
            &done["upgraded"]["moved"],
            &done["upgraded"]["removed"],
            &done["upgraded"]["kept"]
        ),
        (&json!(2), &json!(2), &json!(1)),
        "{done:#}"
    );
    let backup = std::path::PathBuf::from(s(&done["upgraded"], "backup"));
    assert!(backup.is_file(), "{backup:?}");
    assert_eq!(
        f.texts(),
        [
            "user: A question that was rewound\nassistant: Its answer.",
            "user: Move the region\nassistant: The region is moved to the west.\nassistant: The old region is empty now.",
            "user: Rename the bucket\nassistant: The bucket is renamed.",
        ]
    );
    for (memory, needle) in [(&region, "west"), (&empty, "west"), (&bucket, "renamed")] {
        let memory = f.memory(memory);
        let source = f.source(&f.id_of(needle));
        assert_eq!(memory["stale"], false, "{memory:#}");
        assert_eq!(memory["data"]["evidence"][0]["id"], json!(source));
        assert!(
            memory["data"]["native_sources"][&source].is_string(),
            "{memory:#}"
        );
    }
    assert_eq!(f.memory(&rewound)["stale"], false);
    assert_eq!(f.id_of("rewound"), old(9));
    for n in 1..=4 {
        let left = f.holding(&f.source(&old(n)));
        assert!(left.is_empty(), "{n}: {left:?}");
    }

    let before = f.turns();
    let modified = std::fs::metadata(&backup).unwrap().modified().unwrap();
    let again = f.capture(Client::ClaudeCode, &lines(&mixed()));
    assert_eq!(
        (&again["imported"], &again["unchanged"]),
        (&json!(0), &json!(2)),
        "{again:#}"
    );
    assert!(again["upgraded"].is_null(), "{again:#}");
    assert_eq!(f.turns(), before);
    assert_eq!(
        std::fs::metadata(&backup).unwrap().modified().unwrap(),
        modified
    );
}

/// A memory that quotes words the new reading leaves out keeps its source,
/// whole: neither the memory nor the turn is lost.
#[test]
fn a_quoted_row_that_no_turn_holds_is_kept() {
    let f = Fixture::new();
    store_mixed(&f);
    let id = format!("claude-code:{A}:0003");
    let quoted = f.note("Continued", &id, "The region was moved.");
    let stored = f.turns().iter().find(|(i, _)| *i == id).unwrap().1.clone();
    let done = f.capture(Client::ClaudeCode, &lines(&mixed()));
    assert_eq!(done["upgraded"]["kept"], 2, "{done:#}");
    assert!(f.turns().contains(&(id, stored)));
    assert_eq!(f.memory(&quoted)["stale"], false);
    let again = f.capture(Client::ClaudeCode, &lines(&mixed()));
    assert!(again["upgraded"].is_null(), "{again:#}");
}

/// A fork's copies stored by an earlier release go to the parent's turns,
/// whichever transcript is read first, with what cites them.
#[test]
fn stored_copies_of_a_fork_go_to_the_parents_turns() {
    for fork_first in [false, true] {
        let f = Fixture::new();
        for session in [A, B] {
            f.released(
                &format!("claude-code:{session}:0001"),
                Some(&at(1)),
                "user: Move the region\nassistant: The region is moved to the west.",
            );
            f.released(
                &format!("claude-code:{session}:0002"),
                Some(&at(3)),
                "user: Rename the bucket\nassistant: The bucket is renamed.",
            );
        }
        f.released(
            &format!("claude-code:{B}:0003"),
            Some(&at(11)),
            "user: Try the CDN instead\nassistant: The CDN serves it.",
        );
        let cited = f.note(
            "The region is west",
            &format!("claude-code:{B}:0001"),
            "The region is moved to the west.",
        );
        let mut transcripts = [lines(&parent()), lines(&fork())];
        if fork_first {
            transcripts.reverse();
        }
        for transcript in &transcripts {
            f.capture(Client::ClaudeCode, transcript);
        }
        assert_eq!(
            f.turns().len(),
            3,
            "fork first: {fork_first}: {:#?}",
            f.turns()
        );
        let home = f.id_of("west");
        assert!(home.contains(A), "{home}");
        let memory = f.memory(&cited);
        assert_eq!(memory["stale"], false, "{memory:#}");
        assert_eq!(memory["data"]["evidence"][0]["id"], json!(f.source(&home)));
        for n in 1..=3 {
            assert!(
                f.holding(&f.source(&format!("claude-code:{B}:{n:04}")))
                    .is_empty()
            );
        }
    }
}

/// What was computed from a turn, and what names it in a column of its own,
/// follows it when its text is the same, also when two rows become one; what
/// was computed from a text that changed goes.
#[test]
fn what_was_computed_from_a_turn_follows_it() {
    let f = Fixture::new();
    let same = "user: Move the region\nassistant: The region is moved to the west.";
    for session in [A, B] {
        f.released(&format!("claude-code:{session}:0001"), Some(&at(1)), same);
    }
    // The old reading of the second turn lacks its answer.
    f.released(
        &format!("claude-code:{A}:0002"),
        Some(&at(3)),
        "user: Rename the bucket",
    );
    let db = f.store.connect().unwrap();
    let (repo, ws) = (f.repo.as_str(), f.ws());
    let now = "2026-10-06T00:00:00Z";
    let old: Vec<String> = [(A, 1), (B, 1), (A, 2)]
        .iter()
        .map(|(session, n)| f.source(&format!("claude-code:{session}:{n:04}")))
        .collect();
    for (n, source) in old.iter().enumerate() {
        for at in [0, 40] {
            db.execute(
                "INSERT INTO am_vectors(repository_id,identity,source_sha,model_key,dimensions,vector) VALUES(?,?,'s','m',1,'[1]')",
                [repo, &format!("{source}:{at}")],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO am_observer_notes(repository_id,source_id,source_sha256,source_version,step_key,model_key,principal_hash,job_id,source_order,session_date,notes,dropped,created_at) VALUES(?,?,'s','v','k','m','p','j','0',NULL,'[]',0,?)",
            [repo, source, now],
        )
        .unwrap();
        for model in ["m", &format!("m{n}")] {
            db.execute(
                "INSERT INTO am_document_reads(repository_id,source_id,source_sha,model_key,context_hash,claim_ids,created_at) VALUES(?,?,'s',?,'c','[]',?)",
                [repo, source, model, now],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO gf_hints(id,workspace,repository_id,scope,target,weight,state,created_at,updated_at) VALUES(?,?,?,'region',?,1.0,'active',?,?)",
            [&format!("hint {n}"), ws, repo, source, now, now],
        )
        .unwrap();
        for (kind, id) in [
            ("observer_note", format!("{repo}:{source}")),
            ("embedding", format!("{repo}:{source}:0")),
            ("answer", format!("{repo}:cached")),
        ] {
            db.execute(
                "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES(?,?,?,'document',?,?)",
                [ws, kind, &id, source, now],
            )
            .unwrap();
        }
    }
    db.execute(
        "INSERT INTO gf_served(request_hash,workspace,repository_id,question,served,created_at) VALUES('h',?,?,'q',?,?)",
        [ws, repo, &json!(old).to_string(), now],
    )
    .unwrap();
    drop(db);
    for transcript in [lines(&fork()), lines(&parent())] {
        f.capture(Client::ClaudeCode, &transcript);
    }
    let region = f.source(&f.id_of("west"));
    let bucket = f.source(&f.id_of("renamed"));
    for source in &old {
        assert!(
            f.holding(source).is_empty(),
            "{source}: {:?}",
            f.holding(source)
        );
    }
    let db = f.store.connect().unwrap();
    let column = |sql: &str| -> Vec<String> {
        let mut statement = db.prepare(sql).unwrap();
        statement
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        column("SELECT identity FROM am_vectors ORDER BY identity"),
        [format!("{region}:0"), format!("{region}:40")]
    );
    assert_eq!(
        column("SELECT source_id FROM am_observer_notes"),
        [region.as_str()]
    );
    // One read of each model key: two the copies shared, one of its own each.
    assert_eq!(
        column("SELECT model_key FROM am_document_reads ORDER BY model_key"),
        ["m", "m0", "m1"]
    );
    assert_eq!(
        column("SELECT DISTINCT source_id FROM am_document_reads"),
        [region.as_str()]
    );
    let mut hints = column("SELECT target FROM gf_hints");
    hints.sort();
    let mut both = vec![region.clone(), bucket.clone()];
    both.sort();
    assert_eq!(hints, both);
    assert_eq!(
        column("SELECT served FROM gf_served"),
        [json!([region, region, bucket]).to_string()]
    );
    let mut answers = column("SELECT source_id FROM gf_dependencies WHERE dependent_kind='answer'");
    answers.sort();
    assert_eq!(answers, both);
    assert_eq!(
        column("SELECT dependent_id FROM gf_dependencies WHERE dependent_kind='embedding'"),
        [format!("{repo}:{region}:0")]
    );
}

/// A turn forgotten under its old number stays forgotten, and so does a
/// fork's copy of it.
#[test]
fn a_turn_forgotten_by_its_number_stays_forgotten() {
    let f = Fixture::new();
    f.released(
        &format!("claude-code:{A}:0001"),
        Some(&at(1)),
        "user: Move the region\nassistant: The region is moved to the west.",
    );
    f.store
        .maintain(
            f.ws(),
            f.key(),
            "source.forget",
            &f.args(json!({"connector_id":f.connector(),"document_ids":[format!("claude-code:{A}:0001")]})),
        )
        .unwrap();
    let captured = f.capture(Client::ClaudeCode, &lines(&parent()));
    assert_eq!(captured["forgotten_skipped"], 1, "{captured:#}");
    f.capture(Client::ClaudeCode, &lines(&fork()));
    assert!(
        f.texts().iter().all(|text| !text.contains("west")),
        "{:#?}",
        f.texts()
    );
    assert_eq!(f.turns().len(), 2);
}

/// A session whose transcript is gone is left as it is.
#[test]
fn a_session_without_a_transcript_is_left_alone() {
    let f = Fixture::new();
    store_mixed(&f);
    let before = f.turns();
    let other = lines(&[asks(C, 1, "Another session"), says(C, 2, "Yes.")]);
    f.capture(Client::ClaudeCode, &other);
    let after = f.turns();
    assert!(before.iter().all(|turn| after.contains(turn)));
    assert_eq!(after.len(), before.len() + 1);
}
