//! Read-only mode (`--read-only`, `GRAPHICLE_READ_ONLY=1`): a query leaves
//! every file of the data folder byte for byte as it was, a write is refused,
//! and a folder the mode cannot read faithfully is refused before anything
//! is read.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "5c0ffee0-1111-4222-8333-944445555666";

/// Every file under `folder`, with its bytes.
fn files(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                let name = path.strip_prefix(folder).unwrap().display().to_string();
                out.insert(format!("{name}/"), Vec::new());
                stack.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap().display().to_string();
                out.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn graphicle(home: &Path, data: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    crate::child_env::home(&mut command, home);
    command
        .current_dir(cwd)
        .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
        .env_remove("GRAPHICLE_READ_ONLY")
        .arg("--data-dir")
        .arg(data);
    command
}

fn output(mut command: Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::fork_guard::spawn(&mut command)
        .unwrap()
        .wait_with_output()
        .unwrap()
}

fn ok(command: Command) -> String {
    let out = output(command);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn hook(mut command: Command, input: &str) -> Output {
    command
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

/// A completed, uncaptured Claude Code turn in its JSONL transcript shape.
fn claude_transcript(cwd: &Path) -> String {
    let record = |kind: &str, at: &str, message: serde_json::Value| {
        serde_json::json!({
            "type": kind,
            "sessionId": CLAUDE_SESSION,
            "cwd": cwd,
            "gitBranch": "main",
            "timestamp": at,
            "message": message,
        })
    };
    [
        record(
            "user",
            "2026-09-30T10:00:00Z",
            serde_json::json!({"role":"user","content":"Where is the read-only hook marker?"}),
        ),
        record(
            "assistant",
            "2026-09-30T10:00:05Z",
            serde_json::json!({"role":"assistant","content":[
                {"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"marker.md"}}
            ]}),
        ),
        record(
            "user",
            "2026-09-30T10:00:06Z",
            serde_json::json!({"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"The marker stays unchanged."}
            ]}),
        ),
        record(
            "assistant",
            "2026-09-30T10:00:09Z",
            serde_json::json!({"role":"assistant","content":[
                {"type":"text","text":"The read-only hook marker stays unchanged."}
            ]}),
        ),
        record(
            "user",
            "2026-09-30T10:01:00Z",
            serde_json::json!({"role":"user","content":"Confirm the marker."}),
        ),
        record(
            "assistant",
            "2026-09-30T10:01:04Z",
            serde_json::json!({"role":"assistant","content":[
                {"type":"text","text":"Confirmed."}
            ]}),
        ),
    ]
    .iter()
    .map(serde_json::Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
}

#[test]
fn read_only_stop_hook_leaves_the_data_folder_byte_for_byte() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let docs = dir.path().join("docs");
    let writable_data = dir.path().join("writable-data");
    let read_only_data = dir.path().join("read-only-data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("marker.md"), "The marker stays unchanged.\n").unwrap();
    for data in [&writable_data, &read_only_data] {
        let mut sync = graphicle(&home, data, &docs);
        sync.args(["sync", ".", "--json"]);
        ok(sync);
    }
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, claude_transcript(&docs)).unwrap();
    let payload = serde_json::json!({
        "session_id": CLAUDE_SESSION,
        "transcript_path": transcript,
        "cwd": docs,
        "hook_event_name": "Stop",
        "stop_hook_active": false,
    })
    .to_string();

    // Establish that this exact hook and transcript do launch and land the
    // detached import, and measure how long that takes on this test host.
    let began = Instant::now();
    let mut writable = graphicle(&home, &writable_data, &docs);
    writable.args(["hook", "claude-code", "stop"]);
    let result = hook(writable, &payload);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let mut timeline = graphicle(&home, &writable_data, &docs);
        timeline.args(["sessions", "timeline", "--session-id", CLAUDE_SESSION]);
        let timeline = output(timeline);
        if String::from_utf8_lossy(&timeline.stdout).contains("Where is the read-only hook marker?")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the background import never landed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let landing_time = began.elapsed();

    // Give the detached writer a bounded opportunity to close its SQLite
    // sidecars before the temporary directory is removed.
    let settle_deadline = Instant::now() + Duration::from_secs(3);
    while std::fs::read_dir(&writable_data)
        .map(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
            })
        })
        .unwrap_or(false)
        && Instant::now() < settle_deadline
    {
        std::thread::sleep(Duration::from_millis(100));
    }

    let before = files(&read_only_data);
    let mut read_only = graphicle(&home, &read_only_data, &docs);
    read_only.args(["--read-only", "hook", "claude-code", "stop"]);
    let result = hook(read_only, &payload);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let wait = (landing_time * 4)
        .max(Duration::from_secs(2))
        .min(Duration::from_secs(60));
    std::thread::sleep(wait);
    assert!(
        files(&read_only_data) == before,
        "the detached import changed the read-only data folder"
    );
}

#[test]
fn a_read_only_query_leaves_the_data_folder_byte_for_byte() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let docs = dir.path().join("docs");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("ownership.md"),
        "# Ownership\n\nMoving a String transfers ownership; the old binding is no longer valid.\n",
    )
    .unwrap();
    let mut sync = graphicle(&home, &data, &docs);
    sync.args(["sync", ".", "--json"]);
    let synced: serde_json::Value = serde_json::from_str(&ok(sync)).unwrap();
    let project = synced["repository_id"].as_str().unwrap().to_string();
    let arguments = dir.path().join("args.json");
    std::fs::write(
        &arguments,
        serde_json::json!({"question":"What happens when a String moves?","graph_retrieval":false})
            .to_string(),
    )
    .unwrap();
    let before = files(&data);

    // Both ways of asking answer, through the flag and the environment.
    let mut context = graphicle(&home, &data, &docs);
    context.args([
        "--read-only",
        "context",
        "What happens when a String moves?",
    ]);
    assert!(ok(context).contains("ownership.md"));
    let mut call = graphicle(&home, &data, &docs);
    call.env("GRAPHICLE_READ_ONLY", "1").args([
        "call",
        "context",
        "--project",
        &project,
        "--arguments",
        arguments.to_str().unwrap(),
    ]);
    assert!(ok(call).contains("ownership.md"));
    // A write is refused, and changes nothing either.
    std::fs::write(docs.join("more.md"), "# More\n").unwrap();
    let mut write = graphicle(&home, &data, &docs);
    write.args(["--read-only", "sync", "."]);
    let refused = output(write);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("read-only"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(files(&data) == before, "the data folder changed");

    // Without the mode, a query counts the tokens it served: the store
    // changes, as before.
    let mut counted = graphicle(&home, &data, &docs);
    counted.args([
        "call",
        "context",
        "--project",
        &project,
        "--arguments",
        arguments.to_str().unwrap(),
    ]);
    ok(counted);
    assert!(files(&data) != before, "a counted query changes the store");

    // A data folder last used by another version is refused, untouched.
    let stamp = data.join("version.json");
    std::fs::write(&stamp, br#"{"graphicle":"0.0.1"}"#).unwrap();
    let before = files(&data);
    let mut older = graphicle(&home, &data, &docs);
    older.args([
        "--read-only",
        "context",
        "What happens when a String moves?",
    ]);
    let refused = output(older);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("0.0.1"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(files(&data) == before, "the refused folder changed");
}

#[test]
fn read_only_syncs_take_no_freshness_lock() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("readme.md"), "# Read-only sync\n").unwrap();

    let mut init = graphicle(&home, &data, &project);
    init.arg("init");
    ok(init);
    let mut sync = graphicle(&home, &data, &project);
    sync.arg("sync").arg(&project).arg("--no-graph");
    ok(sync);
    std::fs::remove_dir_all(data.join("fresh")).unwrap();
    let before = files(&data);
    assert!(!before.is_empty(), "the data folder snapshot is empty");

    let mut sync = graphicle(&home, &data, &project);
    sync.arg("--read-only")
        .arg("sync")
        .arg(&project)
        .arg("--no-graph");
    let refused = output(sync);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("read-only"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(files(&data) == before, "the data folder changed");
    assert!(!data.join("fresh").exists());

    let mut quiet = graphicle(&home, &data, &project);
    quiet
        .arg("--read-only")
        .arg("sync")
        .arg("--quiet")
        .arg(&project);
    // Whether the hook's sync then succeeds depends on the folder (git or
    // scan, changed or not); either way it writes nothing.
    output(quiet);
    assert!(files(&data) == before, "the data folder changed");
    assert!(!data.join("fresh").exists());
}

/// A data folder on read-only media (here: no write permission anywhere)
/// still answers.
#[cfg(unix)]
#[test]
fn a_read_only_folder_answers_in_read_only_mode() {
    use std::os::unix::fs::PermissionsExt;
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let docs = dir.path().join("docs");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("borrow.md"),
        "# Borrowing\n\nA reference borrows a value.\n",
    )
    .unwrap();
    let mut sync = graphicle(&home, &data, &docs);
    sync.args(["sync", ".", "--json"]);
    ok(sync);
    let lock = |mode: u32| {
        let mut stack = vec![data.clone()];
        let mut all = vec![];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(&next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                all.push(path);
            }
        }
        all.push(data.clone());
        for path in all {
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            let current = permissions.mode();
            permissions.set_mode(if mode == 0 {
                current & !0o222
            } else {
                current | 0o200
            });
            std::fs::set_permissions(&path, permissions).unwrap();
        }
    };
    lock(0);
    let before = files(&data);
    let mut context = graphicle(&home, &data, &docs);
    context.args(["--read-only", "context", "What does a reference do?"]);
    let answered = output(context);
    lock(1);
    assert!(
        answered.status.success(),
        "{}",
        String::from_utf8_lossy(&answered.stderr)
    );
    assert!(String::from_utf8_lossy(&answered.stdout).contains("borrow.md"));
    assert!(files(&data) == before, "the data folder changed");
}

/// A code project whose saved query files are missing (as after an upgrade,
/// whose new build writes its own) still packs in read-only mode, from the
/// graph in the store, and no file appears; a writing command outside the
/// store (`config set`) is refused.
#[test]
fn a_read_only_pack_writes_no_query_file() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let code = dir.path().join("code");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&code).unwrap();
    std::fs::write(
        code.join("prices.py"),
        "def price_with_tax(price):\n    return round(price * 1.2, 2)\n",
    )
    .unwrap();
    let mut sync = graphicle(&home, &data, &code);
    sync.args(["sync", ".", "--json"]);
    ok(sync);
    // Every saved query file goes, as an upgrade leaves them for another
    // build.
    let mut removed = 0;
    let mut stack = vec![data.join("gf-cache")];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.parent().and_then(Path::file_name) == Some("query".as_ref()) {
                std::fs::remove_file(&path).unwrap();
                removed += 1;
            }
        }
    }
    assert!(removed > 0, "the sync saved no query file");
    let before = files(&data);
    let mut pack = graphicle(&home, &data, &code);
    pack.args(["--read-only", "pack", "where is tax added to prices?"]);
    assert!(ok(pack).contains("price_with_tax"));
    let mut set = graphicle(&home, &data, &code);
    set.args(["--read-only", "config", "set", "model", "ollama"]);
    let refused = output(set);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("read-only"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(files(&data) == before, "the data folder changed");
}

/// The Muse Code session map build (`graphicle hook muse pack`, which a
/// session start runs detached) writes its pack into the data folder; in
/// read-only mode, by flag or variable, it writes nothing there.
#[test]
fn a_read_only_muse_pack_build_writes_nothing() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let code = dir.path().join("code");
    let writable_data = dir.path().join("writable-data");
    let read_only_data = dir.path().join("read-only-data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&code).unwrap();
    std::fs::write(
        code.join("prices.py"),
        "def price_with_tax(price):\n    return round(price * 1.2, 2)\n",
    )
    .unwrap();
    let sync = |data: &Path| {
        let mut sync = graphicle(&home, data, &code);
        sync.args(["sync", ".", "--json"]);
        let synced: serde_json::Value = serde_json::from_str(&ok(sync)).unwrap();
        let project = synced["repository_id"].as_str().unwrap().to_string();
        assert!(!project.is_empty(), "the sync returned an empty project id");
        project
    };
    let writable_project = sync(&writable_data);
    let read_only_project = sync(&read_only_data);

    let mut writable = graphicle(&home, &writable_data, &code);
    writable.args(["hook", "muse", "pack", "--project", &writable_project]);
    let built = hook(writable, "");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let pack_folder = writable_data.join(graphicle_runtime::muse_code::PACK_FOLDER);
    let packs: Vec<_> = std::fs::read_dir(&pack_folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    assert_eq!(packs.len(), 1, "expected one Muse pack in {pack_folder:?}");
    let pack = std::fs::read_to_string(&packs[0]).unwrap();
    assert!(pack.contains("price_with_tax"), "{pack}");

    let before = files(&read_only_data);
    let mut pack = graphicle(&home, &read_only_data, &code);
    pack.args(["--read-only", "pack", "where is tax added to prices?"]);
    assert!(ok(pack).contains("price_with_tax"));
    let mut read_only = graphicle(&home, &read_only_data, &code);
    read_only.args([
        "--read-only",
        "hook",
        "muse",
        "pack",
        "--project",
        &read_only_project,
    ]);
    let refused = hook(read_only, "");
    assert!(
        refused.status.success(),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        files(&read_only_data) == before,
        "the muse pack build changed the read-only data folder"
    );

    let mut read_only = graphicle(&home, &read_only_data, &code);
    read_only.env("GRAPHICLE_READ_ONLY", "1").args([
        "hook",
        "muse",
        "pack",
        "--project",
        &read_only_project,
    ]);
    let refused = hook(read_only, "");
    assert!(
        refused.status.success(),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        files(&read_only_data) == before,
        "the muse pack build changed the read-only data folder"
    );
}

/// A backup in the data folder is refused before it writes anything, while a
/// backup explicitly written outside the data folder remains allowed.
#[test]
fn read_only_backup_writes_only_outside_the_data_folder() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!(
            "skipped: read-only mode opens SQLite data folders; GRAPHICLE_DATABASE_URL is set"
        );
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let docs = dir.path().join("docs");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("backup.md"), "# Backup\n\nKeep a safe copy.\n").unwrap();
    let mut sync = graphicle(&home, &data, &docs);
    sync.args(["sync", ".", "--json"]);
    ok(sync);
    let before = files(&data);

    let mut default = graphicle(&home, &data, &docs);
    default.args(["--read-only", "backup"]);
    let refused = output(default);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("would be written into the data folder"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        files(&data) == before,
        "the default backup changed the data folder"
    );
    assert!(!data.join("backups").exists());

    let mut absolute_inside = graphicle(&home, &data, &docs);
    absolute_inside
        .args(["--read-only", "backup"])
        .arg(data.join("copy.sqlite3"));
    let refused = output(absolute_inside);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("would be written into the data folder"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        files(&data) == before,
        "an explicit backup inside the data folder changed it"
    );

    let mut relative_inside = graphicle(&home, &data, &data);
    relative_inside.args(["--read-only", "backup", "copy.sqlite3"]);
    let refused = output(relative_inside);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("would be written into the data folder"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        files(&data) == before,
        "a relative backup inside the data folder changed it"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&data, outside.join("link")).unwrap();
        let mut through_symlink = graphicle(&home, &data, &docs);
        through_symlink
            .args(["--read-only", "backup"])
            .arg(outside.join("link").join("copy.sqlite3"));
        let refused = output(through_symlink);
        assert!(!refused.status.success());
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .contains("would be written into the data folder"),
            "{}",
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(
            files(&data) == before,
            "a backup through a symlink changed the data folder"
        );
    }

    let outside = dir.path().join("outside.sqlite3");
    let mut explicit = graphicle(&home, &data, &docs);
    explicit
        .args(["--read-only", "backup"])
        .arg(outside.as_os_str());
    ok(explicit);
    assert!(outside.is_file(), "the explicit backup was not written");
    assert!(
        files(&data) == before,
        "the explicit backup changed the data folder"
    );
}
