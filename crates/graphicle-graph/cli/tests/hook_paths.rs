//! The guard hook runs before the user allowed the tool call it is told of:
//! a call that names a path on another machine is answered without a look at
//! that path. On Unix `//x` is the local `/x`, so a look would find the file.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn guard(repo: &Path, kind: &str, payload: Value) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
        .args(["hook-guard", kind])
        .current_dir(repo)
        .env("HOME", repo)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("GRAPHICLE_OUT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(payload.to_string().as_bytes()).unwrap();
    drop(stdin);
    String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
}

#[test]
fn a_call_that_names_another_machine_is_not_looked_into() {
    let dir = tempfile::tempdir().unwrap();
    let repo = fs::canonicalize(dir.path()).unwrap();
    fs::create_dir(repo.join(".graphicle")).unwrap();
    let file = repo.join("app.py");
    fs::write(&file, "x = 1\n").unwrap();
    // The graph is newer than the file.
    fs::write(repo.join(".graphicle/graph.json"), "{}").unwrap();
    let away = format!("/{}", file.display());
    std::os::unix::fs::symlink(&away, repo.join("linked.py")).unwrap();
    fs::create_dir(repo.join("sub")).unwrap();
    let read = |path: &str| json!({"tool_name": "Read", "tool_input": {"file_path": path}});
    let grep = |path: &str| json!({"tool_name": "Grep", "tool_input": {"pattern": "// x/y", "path": path}});
    let bash = |command: String| json!({"tool_name": "Bash", "tool_input": {"command": command}});

    for quiet in [
        guard(&repo, "read", read(&away)),
        guard(&repo, "read", read(&away.replace('/', "\\"))),
        guard(&repo, "read", read("linked.py")),
        guard(&repo, "search", grep(&away)),
        guard(&repo, "search", bash(format!("cat {away}"))),
        guard(&repo, "search", bash(format!("grep -rn x '{away}'"))),
        guard(&repo, "search", bash("cat linked.py".into())),
        guard(&repo, "search", bash("ls; head -5 ./linked.py".into())),
        // Seen from the call's folder there is no link, from the project's
        // there is.
        guard(&repo, "read", {
            let mut call = read("linked.py");
            call["cwd"] = json!(repo.join("sub"));
            call
        }),
        guard(&repo, "read", {
            let mut call = read("app.py");
            call["cwd"] = json!(format!("/{}", repo.display()));
            call
        }),
    ] {
        assert_eq!(quiet, "");
    }
    for answered in [
        guard(&repo, "read", read("app.py")),
        guard(&repo, "read", read(&file.display().to_string())),
        guard(&repo, "search", grep(".")),
        guard(&repo, "search", bash("cat app.py".into())),
        guard(&repo, "search", bash("grep -rn x .".into())),
    ] {
        assert!(answered.contains("knowledge graph"), "{answered}");
    }
}
