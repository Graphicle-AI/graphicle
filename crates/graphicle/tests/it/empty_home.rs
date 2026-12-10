//! An empty HOME is unavailable, rather than the current folder.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn output(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::fork_guard::spawn(command)
        .unwrap()
        .wait_with_output()
        .unwrap()
}

fn graphicle(data: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    command
        .current_dir(cwd)
        .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("GRAPHICLE_DATA_DIR")
        .arg("--data-dir")
        .arg(data);
    command
}

#[test]
fn sessions_import_treats_empty_home_as_unavailable() {
    if graphicle_runtime::db::postgres_configured() {
        eprintln!("skipped: this test opens a SQLite data folder; GRAPHICLE_DATABASE_URL is set");
        return;
    }
    let root = TempDir::new().unwrap();
    let home = root.path().join("home");
    let data = root.path().join("data");
    let current = root.path().join("current");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&current).unwrap();

    let mut init = graphicle(&data, root.path());
    crate::child_env::home(&mut init, &home).arg("init");
    let initialized = output(&mut init);
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );

    let run = |empty: bool| {
        let mut command = graphicle(&data, &current);
        command.args(["sessions", "import", "--client", "claude-code"]);
        if empty {
            crate::child_env::home(&mut command, Path::new(""));
        } else {
            command.env_remove("HOME");
        }
        output(&mut command)
    };
    let empty = run(true);
    let removed = run(false);

    assert!(!empty.status.success());
    assert!(!removed.status.success());
    assert_eq!(empty.status.code(), removed.status.code());
    let empty_stdout = String::from_utf8_lossy(&empty.stdout);
    let removed_stdout = String::from_utf8_lossy(&removed.stdout);
    let empty_stderr = String::from_utf8_lossy(&empty.stderr);
    let removed_stderr = String::from_utf8_lossy(&removed.stderr);
    assert_eq!(empty_stdout, removed_stdout);
    assert_eq!(empty_stderr, removed_stderr);
    assert!(
        empty_stderr.contains("Home directory unavailable; pass --path"),
        "{empty_stderr}"
    );
    assert!(current.is_dir());
    let entries: Vec<_> = std::fs::read_dir(&current)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(
        entries.is_empty(),
        "current folder is not empty: {entries:?}"
    );
}
