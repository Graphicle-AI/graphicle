//! Only an argument that a command defines as a path chooses a network share
//! to read from. On Unix `//x/y` stands for the share `y` of the machine `x`
//! and is the local `/x/y`, so a look there would find the file.
#![cfg(unix)]
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(folder: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
        .args(args)
        .current_dir(folder)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", folder)
        // As a hook of Git's has it, from a commit of the repository.
        .env("GIT_AUTHOR_NAME", format!("/{}", folder.display()))
        .output()
        .unwrap()
}

#[test]
fn a_name_that_looks_like_a_share_is_text() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (repo, file) = (base.join("repo"), base.join("elsewhere/a.py"));
    fs::create_dir_all(repo.join(".graphicle")).unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "x = 1\n").unwrap();
    let label = format!("/{}/s/login.py", base.display());
    let graph = repo.join(".graphicle/graph.json");
    fs::write(
        &graph,
        json!({"directed":true,"multigraph":false,"graph":{},"links":[],"nodes":[
            {"id":"a","label":label,"file_type":"code","source_file":"b.py"}]})
        .to_string(),
    )
    .unwrap();
    let print = graphicle::reflect::content_hash(&file);
    fs::write(
        repo.join(".graphicle")
            .join(graphicle::reflect::LEARNING_SIDECAR_NAME),
        json!({"version":1,"nodes":{"a":{"status":"preferred","uses":2,"score":1.0,
            "source_file":format!("/{}", file.display()),"code_fingerprint":print}}})
        .to_string(),
    )
    .unwrap();
    // The entry's file is read, and found unchanged, only on a chosen share.
    let changed = |args: &[&str]| {
        let output = run(&repo, args);
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Lesson: preferred"), "{args:?}: {text}");
        text.contains("code changed since")
    };
    assert!(changed(&["explain", "a"]));
    assert!(changed(&["explain", &label]));
    let shared = format!("/{}", graph.display());
    assert!(!changed(&["explain", "a", "--graph", &shared]));
    assert!(!changed(&["explain", &label, &format!("--graph={shared}")]));
}
