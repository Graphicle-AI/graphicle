//! What a coding agent is told from the project's memory at the moments it
//! can use it (a question about an earlier decision, the start after a
//! compaction, an edit), each only when the configuration turns it on; and
//! the links from memory to code history: commits of captured sessions, and
//! drafts for renamed symbols.
use graphicle_runtime::{
    api::{self, App},
    capture, jobs, local, model,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    store: Store,
    session: local::Session,
    root: std::path::PathBuf,
    repo: String,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store")).unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let session = local::session(&store, true).unwrap();
        let mut f = Self {
            dir,
            store,
            session,
            root,
            repo: String::new(),
        };
        f.write(files);
        f.repo = f.session.project.clone().unwrap();
        f
    }
    /// Write `files` into the project folder and sync it.
    fn write(&mut self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = self.root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        local::sync(&self.store, &mut self.session, &self.root, None).unwrap();
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repo);
        args
    }
    fn command(&self, operation: &str, args: Value) -> graphicle_runtime::Result<Value> {
        let app = App::new(
            self.store.clone(),
            model::Config::default(),
            vec!["localhost".into()],
        )
        .unwrap();
        api::command(
            &app,
            &self.session.workspace,
            &self.session.capability,
            operation,
            &self.args(args),
        )
    }
    fn decision(&self, title: &str, body: &str, path: &str) -> Value {
        self.command(
            "note",
            json!({"title":title,"body":body,"kind":"decision","dependencies":[path]}),
        )
        .unwrap()
    }
    fn settings(&self, on: Value) {
        std::fs::write(
            self.store.directory.join("models.json"),
            json!({"session_memory":on}).to_string(),
        )
        .unwrap();
    }
    fn run(&self, args: &[&str], input: &str) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        command
            .arg("--data-dir")
            .arg(self.store.directory.as_path())
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::fork_guard::spawn(&mut command).unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    /// What Claude Code would add to the context for the hook `event`.
    fn hook(&self, event: &str, mut payload: Value) -> String {
        payload["cwd"] = json!(self.root);
        let output = self.run(&["hook", "claude-code", event], &payload.to_string());
        assert!(output.status.success(), "{output:?}");
        if output.stdout.is_empty() {
            return String::new();
        }
        let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
        s(&printed["hookSpecificOutput"], "additionalContext").to_string()
    }
}

const CACHE: &str = "The response cache holds entries for one hour.";

#[test]
fn a_question_about_an_earlier_decision_gets_the_reviewed_ones_that_match() {
    let mut f = Fixture::new(&[("docs/cache.md", CACHE), ("docs/queue.md", "One queue.")]);
    let note = f.decision("Response cache lifetime", CACHE, "docs/cache.md");
    f.decision("Job queue", "Jobs wait in one queue.", "docs/queue.md");
    let ask = |f: &Fixture, prompt: &str| f.hook("prompt-context", json!({"prompt":prompt}));
    let question = "What did we decide about the response cache?";
    assert_eq!(ask(&f, question), "", "off unless turned on");
    f.settings(json!({"decisions_in_prompts":true}));
    let told = ask(&f, question);
    assert!(told.contains(CACHE), "{told}");
    assert!(told.contains(s(&note, "id")), "{told}");
    assert!(told.contains("docs/cache.md"), "{told}");
    assert!(told.contains("check that they apply"), "{told}");
    assert!(!told.contains("Job queue"), "{told}");
    // Nothing that matches, or no question about a decision: silent.
    assert_eq!(ask(&f, "What did we decide about the billing import?"), "");
    assert_eq!(ask(&f, "Tell me about the response cache please"), "");
    // Its source changed: the decision is no longer shown as current.
    f.write(&[(
        "docs/cache.md",
        "The response cache holds entries for a day.",
    )]);
    assert_eq!(ask(&f, question), "");
}

#[test]
fn the_start_after_a_compaction_quotes_the_sessions_own_requests() {
    let f = Fixture::new(&[("a.md", "Text.")]);
    let transcript = f.dir.path().join("t.jsonl");
    let typed = |text: &str| json!({"type":"user","sessionId":"c-1","message":{"role":"user","content":text}});
    let records = [typed("Move the importer."), typed("Keep its old name.")];
    std::fs::write(
        &transcript,
        records.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let start = |f: &Fixture, source: &str| {
        f.hook(
            "session-start",
            json!({"source":source,"session_id":"c-1","transcript_path":transcript}),
        )
    };
    assert!(!start(&f, "compact").contains("Move the importer."));
    f.settings(json!({"after_compaction":true}));
    let told = start(&f, "compact");
    assert!(
        told.contains(
            "First request:\n> Move the importer.\nLatest request:\n> Keep its old name."
        ),
        "{told}"
    );
    assert!(told.contains("not new requests"), "{told}");
    assert!(!start(&f, "startup").contains("Move the importer."));
}

#[test]
fn an_edit_is_told_the_decisions_linked_to_its_file_once() {
    let mut f = Fixture::new(&[
        ("src/upload.md", "Uploads retry twice."),
        ("src/other.md", "Other."),
    ]);
    let note = f.decision("Upload retries", "Uploads retry twice.", "src/upload.md");
    f.command(
        "note",
        json!({"title":"Upload trivia","body":"Written in May.","kind":"note","dependencies":["src/upload.md"]}),
    )
    .unwrap();
    let edit = |f: &Fixture, session: &str, path: &std::path::Path| {
        f.hook(
            "before-edit",
            json!({"session_id":session,"hook_event_name":"PreToolUse","tool_name":"Edit",
                "tool_input":{"file_path":path}}),
        )
    };
    let upload = f.root.join("src/upload.md");
    assert_eq!(edit(&f, "e-1", &upload), "", "off unless turned on");
    f.settings(json!({"decisions_before_edits":true}));
    let told = edit(&f, "e-1", &upload);
    assert!(told.contains("Upload retries"), "{told}");
    assert!(told.contains(s(&note, "id")), "{told}");
    assert!(!told.contains("trivia"), "only decisions: {told}");
    assert_eq!(edit(&f, "e-1", &upload), "", "once per session");
    assert!(edit(&f, "e-2", std::path::Path::new("src/upload.md")).contains("Upload retries"));
    // Reading the file says nothing and leaves the edit its one time.
    let read = f.hook(
        "before-edit",
        json!({"session_id":"e-4","tool_name":"Read","tool_input":{"file_path":upload}}),
    );
    assert_eq!(read, "");
    assert!(edit(&f, "e-4", &upload).contains("Upload retries"));
    // No decision about the file, or a file outside the project.
    assert_eq!(edit(&f, "e-1", &f.root.join("src/other.md")), "");
    assert_eq!(edit(&f, "e-1", &f.root.join("src/new.md")), "");
    assert_eq!(edit(&f, "e-1", &f.dir.path().join("elsewhere.md")), "");
    f.write(&[("src/upload.md", "Uploads retry five times.")]);
    assert_eq!(
        edit(&f, "e-3", &upload),
        "",
        "a stale decision is not shown"
    );
}

#[test]
fn the_hook_before_an_edit_is_installed_only_while_it_is_on() {
    let f = Fixture::new(&[("a.md", "Text.")]);
    let connect = |f: &Fixture| {
        let output = f.run(&["connect", "claude-code", "--hooks", "--replace"], "");
        assert!(output.status.success(), "{output:?}");
        let text = std::fs::read_to_string(f.root.join(".claude/settings.local.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    assert!(connect(&f)["hooks"].get("PreToolUse").is_none());
    f.settings(json!({"decisions_before_edits":true}));
    let hooks = connect(&f);
    let group = &hooks["hooks"]["PreToolUse"][0];
    assert_eq!(group["matcher"], "Edit|Write|MultiEdit|NotebookEdit");
    assert!(
        s(&group["hooks"][0], "command").ends_with(" hook claude-code before-edit"),
        "{group}"
    );
}

#[test]
fn a_captured_session_is_found_by_the_commit_made_in_it() {
    let f = Fixture::new(&[("a.md", "Text.")]);
    let record = |kind: &str, at: &str, content: Value| {
        json!({"type":kind,"sessionId":"5c0ffee0-1111-4222-8333-944445555666","cwd":f.root,
            "timestamp":at,"message":{"role":kind,"content":content}})
    };
    let transcript = [
        record("user", "2026-05-01T10:00:00Z", json!("Fix the retry and commit it.")),
        record(
            "assistant",
            "2026-05-01T10:00:05Z",
            json!([{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"git commit -am 'Fix the retry'"}}]),
        ),
        record(
            "user",
            "2026-05-01T10:00:06Z",
            json!([{"type":"tool_result","tool_use_id":"t1","content":"[main 1a2b3c4] Fix the retry\n 1 file changed"}]),
        ),
        record("assistant", "2026-05-01T10:00:09Z", json!([{"type":"text","text":"Committed."}])),
        record("user", "2026-05-01T11:00:00Z", json!("Show me [main 7654321] again")),
        record("assistant", "2026-05-01T11:00:09Z", json!([{"type":"text","text":"Here."}])),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    f.store
        .capture_transcript(
            &f.session.workspace,
            &f.session.capability,
            &f.repo,
            capture::Client::ClaudeCode,
            &transcript,
        )
        .unwrap();
    let full = "1a2b3c4d5e6f708192a3b4c5d6e7f80910111213";
    for args in [
        json!({}),
        json!({"commit":full}),
        json!({"commit":"1A2B3C4"}),
    ] {
        let found = f.command("session.commits", args).unwrap();
        assert_eq!(found["total"], 1, "{found}");
        let commit = &found["commits"][0];
        assert_eq!(commit["subject"], "Fix the retry");
        assert_eq!(commit["session_id"], "5c0ffee0-1111-4222-8333-944445555666");
        assert!(s(commit, "source_id").starts_with("connector:"), "{commit}");
    }
    assert_eq!(
        f.command("session.commits", json!({"commit":"7654321"}))
            .unwrap()["total"],
        0
    );
    assert!(
        f.command("session.commits", json!({"commit":"main"}))
            .is_err()
    );
    // Nothing is stored for the link: it goes with the session.
    f.command(
        "session.forget",
        json!({"client":"claude-code","session_id":"5c0ffee0-1111-4222-8333-944445555666"}),
    )
    .unwrap();
    assert_eq!(f.command("session.commits", json!({})).unwrap()["total"], 0);
}
