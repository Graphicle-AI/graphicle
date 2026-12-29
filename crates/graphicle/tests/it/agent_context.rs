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
        self.run_with_env(args, input, &[])
    }
    fn run_with_env(
        &self,
        args: &[&str],
        input: &str,
        envs: &[(&str, &std::path::Path)],
    ) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        command
            .arg("--data-dir")
            .arg(self.store.directory.as_path())
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            command.env(k, v);
        }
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
    fn hook(&self, event: &str, payload: Value) -> String {
        self.hook_with_env(event, payload, &[])
    }
    fn hook_with_env(
        &self,
        event: &str,
        mut payload: Value,
        envs: &[(&str, &std::path::Path)],
    ) -> String {
        payload["cwd"] = json!(self.root);
        let output = self.run_with_env(&["hook", "claude-code", event], &payload.to_string(), envs);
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
    let claude_dir = f.dir.path().join(".claude");
    let transcript = claude_dir.join("projects/test/t.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let typed = |text: &str| json!({"type":"user","sessionId":"c-1","message":{"role":"user","content":text}});
    let records = [typed("Move the importer."), typed("Keep its old name.")];
    std::fs::write(
        &transcript,
        records.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let start = |f: &Fixture, source: &str| {
        f.hook_with_env(
            "session-start",
            json!({"source":source,"session_id":"c-1","transcript_path":transcript}),
            &[("CLAUDE_CONFIG_DIR", &claude_dir)],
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

/// Claude Code runs the hook before it asks for the permission. On macOS and
/// Linux `//x` is `/x`, so the project's own file, spelled as Windows spells
/// one on another computer, would get its decision as soon as the hook
/// looked at it: it does not, through a link neither.
#[cfg(unix)]
#[test]
fn an_edit_of_a_file_on_another_computer_is_not_looked_at() {
    let f = Fixture::new(&[("src/upload.md", "Uploads retry twice.")]);
    f.decision("Upload retries", "Uploads retry twice.", "src/upload.md");
    f.settings(json!({"decisions_before_edits":true}));
    let edit = |session: &str, path: &str| {
        f.hook(
            "before-edit",
            json!({"session_id":session,"hook_event_name":"PreToolUse","tool_name":"Edit",
                "tool_input":{"file_path":path}}),
        )
    };
    let away = format!("/{}", f.root.join("src/upload.md").display());
    assert_eq!(edit("e-1", &away), "");
    std::os::unix::fs::symlink(&away, f.root.join("link.md")).unwrap();
    assert_eq!(edit("e-1", "link.md"), "");
    assert!(edit("e-1", "src/upload.md").contains("Upload retries"));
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

const CODE: &str = "import os\n\n\ndef load_rows(path):\n    return os.stat(path)\n\n\ndef other():\n    return 2\n";

/// A project with [`CODE`], a reviewed decision that quotes `load_rows`, and
/// `after` synced in its place.
fn renamed_to(after: &[(&str, &str)]) -> (Fixture, Value) {
    let mut f = Fixture::new(&[("rows.py", CODE)]);
    jobs::drain_projection(&f.store, &f.repo).unwrap();
    let note = f
        .command(
            "note",
            json!({"title":"Rows are not cached","body":"load_rows reads the disk each time.","kind":"decision",
                "evidence":[{"id":"file:rows.py","quote":"def load_rows(path):\n    return os.stat(path)"}]}),
        )
        .unwrap();
    if !after.iter().any(|(path, _)| *path == "rows.py") {
        std::fs::remove_file(f.root.join("rows.py")).unwrap();
    }
    f.write(after);
    jobs::drain_projection(&f.store, &f.repo).unwrap();
    (f, note)
}

fn memory(f: &Fixture, id: &Value) -> Value {
    f.command("memories", json!({}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == *id)
        .cloned()
        .unwrap()
}

#[test]
fn a_memory_of_a_renamed_symbol_gets_a_draft_and_never_a_new_link_by_itself() {
    let (f, note) = renamed_to(&[("rows.py", &CODE.replace("load_rows", "read_rows"))]);
    let stale = memory(&f, &note["id"]);
    assert!(
        stale["stale_reasons"]
            .to_string()
            .contains("symbol_missing:"),
        "{stale}"
    );
    let made = f.command("learning.relink", json!({})).unwrap();
    let draft = &made["drafts"][0];
    assert_eq!(draft["memory_id"], note["id"], "{made}");
    assert_eq!(draft["renamed_symbols"][0]["old_name"], "load_rows");
    assert_eq!(draft["renamed_symbols"][0]["name"], "read_rows");
    // The memory itself is as it was: withheld, until a member approves.
    let waiting = memory(&f, &note["id"]);
    assert_eq!(
        (&waiting["revision"], &waiting["stale"]),
        (&json!(1), &json!(true))
    );
    let shown = memory(&f, &draft["id"]);
    assert_eq!(shown["state"], "draft");
    assert_eq!(shown["stale"], false, "{shown}");
    assert_eq!(shown["body"], note["body"]);
    assert!(shown["data"]["warnings"].to_string().contains("read_rows"));
    // Asking again gives the same draft.
    let again = f
        .command("learning.relink", json!({"memory_id":note["id"]}))
        .unwrap();
    assert_eq!(again["drafts"][0]["id"], draft["id"], "{again}");
    assert_eq!(again["drafts"][0]["replayed"], true);
    f.command(
        "learning.review",
        json!({"memory_id":draft["id"],"expected_revision":1,"decision":"approve",
            "maintainer":"Ana","reason":"Same function, new name"}),
    )
    .unwrap();
    let current = memory(&f, &note["id"]);
    assert_eq!(
        (&current["revision"], &current["stale"]),
        (&json!(2), &json!(false))
    );
    assert_eq!(
        current["data"]["symbols"][0]["identity"]["qualified_name"],
        "read_rows"
    );
}

#[test]
fn a_rename_that_is_not_clear_gives_no_draft() {
    let renamed = CODE.replace("load_rows", "read_rows");
    let changed = renamed.replace("os.stat(path)", "os.stat(path).st_size");
    let twice = format!("{renamed}\n\ndef scan_rows(path):\n    return os.stat(path)\n");
    let gone = "import os\n\n\ndef other():\n    return 2\n";
    for (case, after) in [
        ("the code changed too", vec![("rows.py", changed.as_str())]),
        ("two candidates", vec![("rows.py", twice.as_str())]),
        ("removed", vec![("rows.py", gone)]),
        ("moved as well", vec![("io/rows.py", renamed.as_str())]),
    ] {
        let (f, note) = renamed_to(&after);
        let made = f.command("learning.relink", json!({})).unwrap();
        assert_eq!(made["drafts"], json!([]), "{case}: {made}");
        assert_eq!(
            made["no_clear_rename"][0]["memory_id"], note["id"],
            "{case}"
        );
        assert_eq!(memory(&f, &note["id"])["stale"], true, "{case}");
    }
}

#[test]
fn a_renamed_symbols_draft_keeps_the_other_links_and_does_not_guess() {
    let relink = |before: &str, evidence: Value, extra: Value, after: &str| {
        let mut f = Fixture::new(&[("rows.py", before)]);
        jobs::drain_projection(&f.store, &f.repo).unwrap();
        let mut args = json!({"title":"Rows","body":"How rows are read.","kind":"decision","evidence":evidence});
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        let note = f.command("note", args).unwrap();
        f.write(&[("rows.py", after)]);
        jobs::drain_projection(&f.store, &f.repo).unwrap();
        let made = f.command("learning.relink", json!({})).unwrap();
        (f, note, made)
    };
    let quote = |text: &str| json!([{"id":"file:rows.py","quote":text}]);
    let load = quote("    return os.stat(path)");
    // Another symbol named without a quote stays linked beside the new name,
    // and a change to it withholds the memory as before.
    let other = json!({"symbols":[{"path":"rows.py","qualified_name":"other"}]});
    let after = CODE.replace("load_rows", "read_rows");
    let (mut f, note, made) = relink(CODE, load.clone(), other.clone(), &after);
    let draft = &made["drafts"][0];
    f.command(
        "learning.review",
        json!({"memory_id":draft["id"],"expected_revision":1,"decision":"approve","maintainer":"Ana","reason":"Read"}),
    )
    .unwrap();
    assert_eq!(memory(&f, &note["id"])["stale"], false);
    f.write(&[("rows.py", &after.replace("return 2", "return 3"))]);
    jobs::drain_projection(&f.store, &f.repo).unwrap();
    assert_eq!(memory(&f, &note["id"])["stale"], true);
    // It changed together with the rename: nothing is drafted over it.
    let (_, _, made) = relink(
        CODE,
        load.clone(),
        other,
        &after.replace("return 2", "return 3"),
    );
    assert_eq!(made["drafts"], json!([]), "{made}");
    // Deleted beside a twin that was there before.
    let twin = format!("{CODE}\n\ndef scan_rows(path):\n    return os.stat(path)\n");
    let left = twin.replace("def load_rows(path):\n    return os.stat(path)\n\n\n", "");
    let quoted = quote("def load_rows(path):\n    return os.stat(path)");
    let (_, note, made) = relink(&twin, quoted.clone(), json!({}), &left);
    assert_eq!(made["drafts"], json!([]), "{made}");
    assert_eq!(made["no_clear_rename"][0]["memory_id"], note["id"]);
    // A class is compared by its first lines only, so it is never clear.
    let class = |name: &str, method: &str| {
        format!("class {name}:\n    def {method}(self):\n        return 1\n")
    };
    let (_, _, made) = relink(
        &class("AuthGuard", "check"),
        quote("class AuthGuard:"),
        json!({}),
        &class("RequestLog", "write"),
    );
    assert_eq!(made["drafts"], json!([]), "{made}");
}
