//! Read-only mode (`--read-only`, `GRAPHICLE_READ_ONLY=1`) refuses setup and
//! agent connection changes before they can change the data folder or agent files.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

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

#[test]
fn read_only_setup_connect_and_disconnect_are_refused_and_change_nothing() {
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

    // Prove that this client path is active and records its agent-file change.
    let mut connect = graphicle(&home, &data, &code);
    connect.args(["connect", "cursor"]);
    ok(connect);
    assert!(
        data.join("agent-changes.json").is_file(),
        "connect cursor did not write the expected agent change record"
    );

    let before = files(&data);
    let home_before = files(&home);
    let code_before = files(&code);

    let assert_refused_without_changes = |command| {
        let refused = output(command);
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success());
        assert!(
            stderr.contains(graphicle_runtime::db::READ_ONLY_REFUSAL),
            "{stderr}"
        );
        assert!(!stderr.contains("Storage operation failed"), "{stderr}");
        assert!(files(&data) == before, "the data folder changed");
        assert!(files(&home) == home_before, "the agent home changed");
        assert!(files(&code) == code_before, "the project folder changed");
    };

    for args in [
        ["--read-only", "setup", "--yes"],
        ["--read-only", "connect", "cursor"],
        ["--read-only", "connect", "claude-code"],
        ["--read-only", "disconnect", "cursor"],
    ] {
        let mut command = graphicle(&home, &data, &code);
        command.args(args);
        assert_refused_without_changes(command);
    }

    let mut from_environment = graphicle(&home, &data, &code);
    from_environment
        .env("GRAPHICLE_READ_ONLY", "1")
        .args(["connect", "cursor"]);
    assert_refused_without_changes(from_environment);
}
