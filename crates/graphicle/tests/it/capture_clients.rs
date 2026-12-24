//! Cursor's transcripts and OpenCode's database become captured turns like
//! the other clients', and the capture hook upgrades a project's older turns.
use graphicle_runtime::{
    local,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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
    fn import(&self, client: &str, path: Option<&Path>) -> Value {
        let mut command = self.command();
        command.args(["sessions", "import", "--client", client]);
        if let Some(path) = path {
            command.arg("--path").arg(path);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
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
    fn texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self.turns().into_iter().map(|(_, text)| text).collect();
        texts.sort();
        texts
    }
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// Cursor names the project by the folder in the transcript's path and puts
/// what it adds to a prompt around the person's words.
#[test]
fn cursor_transcripts_are_captured() {
    let f = Fixture::new();
    let folder: String = f
        .root
        .to_string_lossy()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let said = |role: &str, content: Value| json!({"role":role,"message":{"content":content}});
    let transcript = lines(&[
        said(
            "user",
            json!([{"type":"text","text":"<open_files>\nsrc/a.rs\n</open_files>\n<user_query>\nMove the region\n</user_query>"}]),
        ),
        said(
            "assistant",
            json!([{"type":"text","text":"Moving it."},{"type":"tool_use","name":"edit_file","input":{"path":"src/a.rs"}}]),
        ),
        said("assistant", json!([{"type":"text","text":"Moved."}])),
        json!({"type":"turn_ended","status":"completed"}),
        said(
            "user",
            json!([{"type":"text","text":"<private>Hidden</private>"}]),
        ),
        said(
            "assistant",
            json!([{"type":"text","text":"The hidden answer."}]),
        ),
        said("user", json!([{"type":"text","text":"Now the CDN"}])),
    ]);
    let projects = f.dir.path().join(".cursor/projects");
    for (folder, id) in [(folder.as_str(), ID), ("somewhere-else", "other")] {
        let sessions = projects.join(folder).join("agent-transcripts").join(id);
        std::fs::create_dir_all(sessions.join("subagents")).unwrap();
        std::fs::write(sessions.join(format!("{id}.jsonl")), &transcript).unwrap();
        std::fs::write(sessions.join("subagents/x.jsonl"), &transcript).unwrap();
    }
    let report = f.import("cursor", None);
    assert_eq!(report["transcripts"], 2, "{report:#}");
    assert_eq!(report["turns_imported"], 1, "{report:#}");
    assert_eq!(report["skipped_outside_synced_projects"], 1, "{report:#}");
    assert_eq!(
        f.turns(),
        [(
            format!("cursor:{ID}:0001"),
            "user: Move the region\nassistant: Moving it.\ntool edit_file: {\"path\":\"src/a.rs\"}\nassistant: Moved.".to_string()
        )]
    );
    assert_eq!(f.import("cursor", None)["turns_imported"], 0);

    // Its stop hook names the conversation and the folder.
    let mut longer = transcript;
    longer.push_str(&lines(&[
        said("assistant", json!([{"type":"text","text":"Done too."}])),
        json!({"type":"turn_ended","status":"completed"}),
    ]));
    std::fs::write(
        projects
            .join(&folder)
            .join(format!("agent-transcripts/{ID}/{ID}.jsonl")),
        longer,
    )
    .unwrap();
    let mut command = f.command();
    command.args(["hook", "cursor", "stop"]);
    let input = json!({"conversation_id":ID,"workspace_roots":[f.root]}).to_string();
    hook(command, &input);
    wait_until(|| f.turns().len() == 2);
}

/// Cursor gives `my_app` and `my/app` one name. A session of the second, which
/// is no project here, is not put into the project of the first: neither by
/// the hook, which knows the folder, nor by an import, which cannot tell.
#[test]
fn a_cursor_session_of_another_folder_of_the_same_name_stays_out() {
    let f = Fixture::new();
    let folder: String = f
        .root
        .to_string_lossy()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let said = |role: &str, text: &str| json!({"role":role,"message":{"content":[{"type":"text","text":text}]}});
    let transcript = |id: &str, text: &str| {
        let path = f.dir.path().join(format!(
            ".cursor/projects/{folder}/agent-transcripts/{id}/{id}.jsonl"
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            lines(&[
                said("user", text),
                said("assistant", "Done."),
                json!({"type":"turn_ended","status":"completed"}),
            ]),
        )
        .unwrap();
        path
    };
    let other = f.root.parent().unwrap().join("my/app");
    std::fs::create_dir_all(&other).unwrap();
    let private = transcript("private", "The private plan");
    let report = f.import("cursor", None);
    assert_eq!(report["turns_imported"], 0, "{report:#}");
    assert_eq!(report["skipped_outside_synced_projects"], 1, "{report:#}");
    let stop = |path: &Path, root: &Path| {
        let mut command = f.command();
        command.args(["hook", "cursor", "stop"]);
        let input = json!({"transcript_path":path,"workspace_roots":["/elsewhere",root]});
        hook(command, &input.to_string());
    };
    stop(&private, &other);
    // The project's own session, told apart by the hook.
    let own = transcript("own", "The public plan");
    stop(&own, &f.root);
    wait_until(|| !f.turns().is_empty());
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(f.texts(), ["user: The public plan\nassistant: Done."]);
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

fn database(f: &Fixture) -> (PathBuf, rusqlite::Connection) {
    let folder = f.dir.path().join(".local/share/opencode");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("opencode.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    (path, db)
}

/// OpenCode 1: roles in `message`, texts and tool calls in `part`.
#[test]
fn opencode_sessions_are_captured_from_its_database() {
    let f = Fixture::new();
    let (path, db) = database(&f);
    db.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY,parent_id TEXT,directory TEXT,time_created INTEGER,time_updated INTEGER);
         CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,time_created INTEGER,data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,session_id TEXT,data TEXT);",
    )
    .unwrap();
    let root = f.root.to_string_lossy().into_owned();
    for (id, parent, folder) in [
        ("ses_1", None, root.as_str()),
        ("ses_sub", Some("ses_1"), root.as_str()),
        ("ses_far", None, "/somewhere/else"),
    ] {
        db.execute(
            "INSERT INTO session VALUES(?,?,?,1000,2000)",
            rusqlite::params![id, parent, folder],
        )
        .unwrap();
        let running = json!({"type":"tool","tool":"bash","callID":"c2","state":{"status":"running","input":{"command":"sleep"}}});
        let messages = [
            (
                1,
                json!({"role":"user"}),
                vec![
                    json!({"type":"text","text":"Move the region"}),
                    json!({"type":"text","text":"file contents","synthetic":true}),
                ],
            ),
            (
                2,
                json!({"role":"assistant"}),
                vec![
                    json!({"type":"reasoning","text":"secret thoughts"}),
                    json!({"type":"tool","tool":"bash","callID":"c1","state":{"status":"completed","input":{"command":"mv"},"output":"moved","metadata":{"exit":0}}}),
                    json!({"type":"text","text":"Moved."}),
                ],
            ),
            (
                3,
                json!({"role":"assistant","summary":true}),
                vec![json!({"type":"text","text":"A summary."})],
            ),
            (
                4,
                json!({"role":"user"}),
                vec![json!({"type":"text","text":"Now the CDN"})],
            ),
            (5, json!({"role":"assistant"}), vec![running]),
        ];
        for (n, data, parts) in messages {
            db.execute(
                "INSERT INTO message VALUES(?,?,?,?)",
                rusqlite::params![
                    format!("{id}-m{n}"),
                    id,
                    1_790_000_000_000_i64 + n,
                    data.to_string()
                ],
            )
            .unwrap();
            for (at, part) in parts.iter().enumerate() {
                db.execute(
                    "INSERT INTO part VALUES(?,?,?,?)",
                    rusqlite::params![
                        format!("{id}-p{n}{at}"),
                        format!("{id}-m{n}"),
                        id,
                        part.to_string()
                    ],
                )
                .unwrap();
            }
        }
    }
    let report = f.import("opencode", None);
    assert_eq!(report["transcripts"], 2, "{report:#}");
    assert_eq!(report["skipped_outside_synced_projects"], 1, "{report:#}");
    let turns = f.turns();
    assert_eq!(turns.len(), 1, "the second is not finished: {turns:#?}");
    assert!(turns[0].0.starts_with("opencode:ses_1:r"), "{}", turns[0].0);
    assert_eq!(
        turns[0].1,
        "user: Move the region\ntool bash: {\"command\":\"mv\"}\ntool bash output: moved\nassistant: Moved."
    );
    assert_eq!(f.import("opencode", Some(&path))["turns_imported"], 0);
}

/// OpenCode 2: texts in `session_message`; a fork copies messages under new
/// ids and keeps their times.
#[test]
fn an_opencode_forks_copies_are_stored_once() {
    let f = Fixture::new();
    let (_, db) = database(&f);
    db.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY,parent_id TEXT,fork_session_id TEXT,directory TEXT,time_created INTEGER,time_updated INTEGER);
         CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,time_created INTEGER,data TEXT);
         CREATE TABLE session_part(id TEXT PRIMARY KEY,message_id TEXT,type TEXT,ordinal INTEGER,data TEXT);",
    )
    .unwrap();
    let root = f.root.to_string_lossy().into_owned();
    let message = |id: &str, session: &str, kind: &str, at: i64, text: &str| {
        let data = match kind {
            "user" => json!({"text":text}),
            _ => json!({"content":[{"type":"text","text":text}]}),
        };
        db.execute(
            "INSERT INTO session_message VALUES(?,?,?,?,?)",
            rusqlite::params![id, session, kind, at, data.to_string()],
        )
        .unwrap();
    };
    // The third is a fork of the fork; the newest is read first.
    for (n, (id, from)) in [
        ("ses_a", None),
        ("ses_b", Some("ses_a")),
        ("ses_c", Some("ses_b")),
    ]
    .into_iter()
    .enumerate()
    {
        let n = n as i64;
        db.execute(
            "INSERT INTO session_v2 VALUES(?,NULL,?,?,?,?)",
            rusqlite::params![id, from, root, 1000 * n, 1000 * n + 500],
        )
        .unwrap();
        for m in 0..=n {
            message(
                &format!("{id}-u{m}"),
                id,
                "user",
                1000 * m + 1,
                &format!("Question {m}"),
            );
            message(
                &format!("{id}-w{m}"),
                id,
                "assistant",
                1000 * m + 2,
                &format!("Answer {m}."),
            );
        }
    }
    let report = f.import("opencode", None);
    assert_eq!(report["transcripts"], 3, "{report:#}");
    assert_eq!(
        f.texts(),
        [
            "user: Question 0\nassistant: Answer 0.",
            "user: Question 1\nassistant: Answer 1.",
            "user: Question 2\nassistant: Answer 2.",
        ]
    );
    let ids: Vec<String> = f.turns().into_iter().map(|(id, _)| id).collect();
    for (id, session) in ids.iter().zip(["ses_a", "ses_b", "ses_c"]) {
        assert!(id.contains(session), "{ids:?}");
    }
    assert_eq!(f.import("opencode", None)["turns_imported"], 0);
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
