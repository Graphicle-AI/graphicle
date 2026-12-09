//! The section command (`section`, MCP `get_section`) reads a file with
//! the lookup commands' guards: a regular file only, opened without
//! following a link at its last part or waiting on a named pipe, and at
//! most `sections::MAX_READ_BYTES` (10 MiB) read. Graphicle's own limit:
//! upstream reads any size.
use graphicle::sections::{MAX_READ_BYTES, read_section};
use serde_json::json;
use std::fs;

fn heading(source_file: &str) -> serde_json::Value {
    json!({"label": "Notes", "node_kind": "heading", "source_file": source_file,
        "source_location": "L1"})
}

#[test]
fn a_file_past_the_read_limit_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut text = String::from("# Notes\n");
    let line = "padding padding padding padding padding padding padding\n";
    while (text.len() as u64) <= MAX_READ_BYTES {
        text.push_str(line);
    }
    fs::write(root.join("big.md"), &text).unwrap();
    let reason = read_section(&heading("big.md"), &root, 8000).unwrap_err();
    assert!(
        reason.contains("Could not read big.md") && reason.contains("larger than"),
        "{reason}"
    );
    // At the limit it is read.
    let mut text = String::from("# Notes\nkept\n");
    text.push_str(&"x".repeat(MAX_READ_BYTES as usize - text.len()));
    fs::write(root.join("edge.md"), &text).unwrap();
    let section = read_section(&heading("edge.md"), &root, 8000).unwrap();
    assert!(
        section.text.starts_with("# Notes\nkept"),
        "{}",
        section.text
    );
}

/// A named pipe in a Markdown file's place is refused at once, not waited
/// on.
#[cfg(unix)]
#[test]
fn a_named_pipe_is_refused_without_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(root.join("pipe.md"))
        .status()
        .unwrap();
    assert!(status.success());
    let (r, n) = (root.clone(), heading("pipe.md"));
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(read_section(&n, &r, 8000));
    });
    let result = receive
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the read waited on the pipe");
    let reason = result.unwrap_err();
    assert!(reason.contains("Could not read pipe.md"), "{reason}");
}
