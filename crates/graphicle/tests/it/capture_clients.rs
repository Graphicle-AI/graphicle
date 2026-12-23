//! The capture hook upgrades a project's older turns.
use graphicle_runtime::{
    local,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ID: &str = "dddddddd-1111-4222-8333-444455556666";

struct Fixture {
    dir: TempDir,
    store: Store,
    session: local::Session,
    root: PathBuf,
    repo: String,
}

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store")).unwrap();
        let root = dir.path().join("my_app");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("README.md"), "A small service.\n").unwrap();
        let mut session = local::session(&store, true).unwrap();
        local::sync(&store, &mut session, &root, None).unwrap();
        let repo = session.project.clone().unwrap();
        let root = root.canonicalize().unwrap();
        Self {
            dir,
            store,
            session,
            root,
            repo,
        }
    }
    /// The program with a home of its own.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut command, self.dir.path());
        command
            .env_remove("XDG_DATA_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .arg("--data-dir")
            .arg(self.store.directory.as_path())
            .stdin(Stdio::null());
        command
    }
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
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

fn hook(mut command: Command, input: &str) {
    use std::io::Write;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn wait_until(done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "it never happened");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// After a session ends, the hook's import also gives the project's other
/// sessions their lasting ids, from the client's own transcripts, once; a
/// session whose transcript is gone stays as it is.
#[test]
fn the_hook_upgrades_the_projects_older_sessions_once() {
    let f = Fixture::new();
    let (connector, _) = f
        .store
        .agent_connector(&f.session.workspace, &f.session.capability, &f.repo)
        .unwrap();
    let text = "user: Move the region\nassistant: Moved.";
    for session in [ID, "gone"] {
        f.store
            .import_documents(
                &f.session.workspace,
                &f.session.capability,
                &json!({"repository_id":f.repo,"connector_id":connector,"documents":[{
                    "id":format!("claude-code:{session}:0001"),"title":"Turn 1","content":text,
                    "source_timestamp":"2026-10-05T10:01:00Z","metadata":{"client":"claude-code"}}]}),
            )
            .unwrap();
    }
    let transcript = |session: &str, question: &str| {
        let row = |kind: &str, n: usize, content: Value| {
            json!({"type":kind,"sessionId":session,"cwd":f.root,"uuid":format!("{session}-{n}"),"promptId":format!("{session}-p{n}"),
                "timestamp":format!("2026-10-05T10:0{n}:00Z"),"message":{"role":kind,"content":content}})
        };
        lines(&[
            row("user", 1, json!(question)),
            row("assistant", 2, json!([{"type":"text","text":"Moved."}])),
        ])
    };
    let folder = f.dir.path().join(".claude/projects/app");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(format!("{ID}.jsonl")),
        transcript(ID, "Move the region"),
    )
    .unwrap();
    let now = folder.join("now.jsonl");
    std::fs::write(&now, transcript("now", "Move the CDN")).unwrap();
    let mut command = f.command();
    command.args(["hook", "claude-code", "stop"]);
    hook(command, &json!({"transcript_path":now}).to_string());
    let moved = || {
        f.turns()
            .iter()
            .any(|(id, _)| id.starts_with(&format!("claude-code:{ID}:r")))
    };
    wait_until(moved);
    wait_until(|| f.turns().len() == 3);
    let turns = f.turns();
    assert!(
        turns.contains(&("claude-code:gone:0001".into(), text.into())),
        "{turns:#?}"
    );
    let db = f.store.connect().unwrap();
    let config = || -> Value {
        let text: String = db
            .query_row(
                "SELECT config FROM am_connectors WHERE id=?",
                [&connector],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    };
    wait_until(|| s(&config()["turn_upgrade"], "claude-code") == "done");
    assert_eq!(config()["acl"]["workspace_readers"], false);
}
