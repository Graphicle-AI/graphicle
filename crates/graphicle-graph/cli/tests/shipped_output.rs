//! An output folder that came with the repository: a folder it names on
//! another machine is not used. On Unix a path that begins with `//` stands
//! for one: it is the local path without the first slash.
#![cfg(unix)]
use std::{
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
        .output()
        .unwrap()
}

#[test]
fn an_update_without_a_path_does_not_go_to_another_machine() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (repo, elsewhere) = (base.join("repo"), base.join("elsewhere"));
    std::fs::create_dir_all(repo.join(".graphicle")).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("a.py"), "def a():\n    return 1\n").unwrap();
    let marker = repo.join(".graphicle/.graphicle_root");
    std::fs::write(&marker, format!("/{}", elsewhere.display())).unwrap();
    let output = run(&repo, &["update"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("on another machine"),
        "{output:?}"
    );
    assert!(!elsewhere.join(".graphicle").exists());
    // The same folder named by the user, or recorded as a local one, is used.
    std::fs::write(&marker, elsewhere.to_str().unwrap()).unwrap();
    let output = run(&repo, &["update"]);
    assert!(output.status.success(), "{output:?}");
    assert!(elsewhere.join(".graphicle/graph.json").exists());
}

#[test]
fn a_document_with_a_huge_table_offset_does_not_end_the_program() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    let row = r#"<w:tr><w:trPr><w:gridBefore w:val="1000000000000"/></w:trPr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc></w:tr>"#;
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>{row}</w:tbl></w:body></w:document>"#
    );
    std::fs::write(
        repo.join("t.docx"),
        common::zip(&[("word/document.xml", &document)]),
    )
    .unwrap();
    std::fs::write(repo.join("a.py"), "def a():\n    return 1\n").unwrap();
    let output = run(&repo, &["extract", ".", "--code-only"]);
    assert!(output.status.success(), "{output:?}");
}

#[allow(dead_code)]
mod common;
