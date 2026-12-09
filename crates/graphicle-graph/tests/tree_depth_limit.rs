//! The parse-tree depth limit: a file whose syntax tree nests deeper than
//! `MAX_TREE_DEPTH` is skipped, reported as a failed source with upstream's
//! `recursion_limit_exceeded` error, instead of walked by the recursive
//! extractors. Graphicle's own hardening (upstream skips such a file when
//! Python's recursion limit is exceeded). Each language family gets a
//! generated file of nested brackets just past the limit; the same run
//! still extracts an ordinary file next to it.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::base::{MAX_TREE_DEPTH, TOO_DEEP_ERROR, tree_depth};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// (file name, text before, opening bracket, innermost, closing bracket,
/// text after): `before + open*n + inner + close*n + after` nests `n` deep.
const FAMILIES: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("deep.py", "x = ", "(", "1", ")", "\n"),
    ("deep.js", "const x = ", "(", "1", ")", ";\n"),
    ("deep.ts", "const x: number = ", "(", "1", ")", ";\n"),
    ("deep.c", "int x = ", "(", "1", ")", ";\n"),
    ("deep.cpp", "int x = ", "(", "1", ")", ";\n"),
    ("Deep.java", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("Deep.cs", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("deep.go", "package deep\n\nvar x = ", "(", "1", ")", "\n"),
    ("deep.rs", "fn deep() { let _x = ", "(", "1", ")", "; }\n"),
    ("deep.rb", "x = ", "(", "1", ")", "\n"),
    ("deep.php", "<?php\n$x = ", "(", "1", ")", ";\n"),
    ("deep.sh", "", "( ", "true", " )", "\n"),
    ("deep.swift", "let x = ", "(", "1", ")", "\n"),
    (
        "deep.scala",
        "object Deep { val x = ",
        "(",
        "1",
        ")",
        " }\n",
    ),
    ("deep.lua", "local x = ", "(", "1", ")", "\n"),
];

/// An ordinary file per family, to show the run goes on.
fn ordinary(name: &str) -> (&'static str, &'static str) {
    match Path::new(name).extension().and_then(|e| e.to_str()) {
        Some("py") => ("ok.py", "def fine():\n    return 1\n"),
        Some("sh") => ("ok.sh", "fine() {\n  echo 1\n}\n"),
        Some("go") => ("ok.go", "package deep\n\nfunc Fine() int { return 1 }\n"),
        _ => ("ok.js", "function fine() { return 1; }\n"),
    }
}

fn nested(spec: &(&str, &str, &str, &str, &str, &str), n: usize) -> String {
    let (_, before, open, inner, close, after) = *spec;
    format!(
        "{before}{}{inner}{}{after}",
        open.repeat(n),
        close.repeat(n)
    )
}

fn run(root: &Path, paths: &[PathBuf]) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

#[test]
fn files_nested_past_the_limit_are_skipped_in_every_family() {
    for spec in FAMILIES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let deep = root.join(spec.0);
        std::fs::write(&deep, nested(spec, MAX_TREE_DEPTH + 50)).unwrap();
        let (ok_name, ok_text) = ordinary(spec.0);
        let ok = root.join(ok_name);
        std::fs::write(&ok, ok_text).unwrap();
        let out = run(&root, &[deep.clone(), ok.clone()]);
        let deep_text = deep.to_string_lossy().into_owned();
        let failed = strings(&out["failed_sources"]);
        assert!(failed.contains(&deep_text), "{}: {failed:?}", spec.0);
        let content = strings(&out["content_failed_sources"]);
        assert!(content.contains(&deep_text), "{}: {content:?}", spec.0);
        assert!(
            !failed.contains(&ok.to_string_lossy().into_owned()),
            "{}: {failed:?}",
            spec.0
        );
        let sources: Vec<String> = out["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["source_file"].as_str())
            .map(str::to_string)
            .collect();
        assert!(
            sources.iter().all(|s| !s.ends_with(spec.0)),
            "{}: nodes from the skipped file",
            spec.0
        );
        assert!(
            sources.iter().any(|s| s.ends_with(ok_name)),
            "{}: the ordinary file was not extracted",
            spec.0
        );
    }
}

#[test]
fn a_skipped_file_records_the_recursion_limit_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let deep = root.join("deep.py");
    std::fs::write(&deep, nested(&FAMILIES[0], MAX_TREE_DEPTH + 10)).unwrap();
    let result = graphicle::extract::extract_file(&deep, Some(&root));
    assert_eq!(result["error"], TOO_DEEP_ERROR, "{result}");
    assert_eq!(result["content_failure"], true, "{result}");
    assert_eq!(result["nodes"], serde_json::json!([]));
}

#[test]
fn tree_depth_counts_levels_without_recursion() {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .unwrap();
    let shallow = parser.parse("x = 1\n", None).unwrap();
    let base = tree_depth(&shallow, usize::MAX);
    assert!(base >= 3, "{base}");
    // Each pair of brackets adds a level.
    let deeper = parser.parse(nested(&FAMILIES[0], 10), None).unwrap();
    assert!(tree_depth(&deeper, usize::MAX) >= base + 10);
    // The count stops just past `stop`.
    let deep = parser.parse(nested(&FAMILIES[0], 50_000), None).unwrap();
    assert_eq!(tree_depth(&deep, 100), 101);
    assert!(tree_depth(&deep, usize::MAX) > 50_000);
}

#[test]
fn files_just_under_the_limit_extract_on_an_eight_mib_stack() {
    // The main thread's stack (8 MiB) runs a sequential extraction; a file
    // just under the limit must be walked there without exhausting it, in
    // this debug build too (whose frames are larger than a release build's).
    for spec in FAMILIES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(spec.0);
        std::fs::write(&path, nested(spec, MAX_TREE_DEPTH - 10)).unwrap();
        let (r, p) = (root.clone(), path.clone());
        let out = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || run(&r, &[p]))
            .unwrap()
            .join()
            .unwrap();
        let failed = strings(&out["failed_sources"]);
        assert!(
            !failed.contains(&path.to_string_lossy().into_owned()),
            "{}: {failed:?}",
            spec.0
        );
    }
}
