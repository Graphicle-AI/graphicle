// Adapted from Graphify 0.9.119, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cobol.py, tests/test_python_lambda_shadowing.py,
// tests/test_python_param_calls.py, tests/test_go_shadowed_imports.py,
// tests/test_go_package_types.py
//! Extraction changes ported from Graphify 0.9.119: COBOL `GO TO`, Python
//! calls through parameters and lambda parameters (#5418), Go receivers
//! that shadow an import (#5409) and per-directory Go type folds (#5304).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(dir.path().join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

/// `(source label, target label, context)` of every calls edge.
fn calls(r: &Value) -> Vec<(String, String, String)> {
    let nodes = r["nodes"].as_array().unwrap();
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .unwrap_or("")
            .to_string()
    };
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                label(&e["source"]),
                label(&e["target"]),
                e["context"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn calls_to(r: &Value, from: &str, to: &str) -> bool {
    calls(r).iter().any(|(s, t, _)| s == from && t == to)
}

#[test]
fn cobol_go_to_links_the_paragraph_it_jumps_to() {
    let src = "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. JUMPS.\n       PROCEDURE DIVISION.\n       MAIN-PARA.\n           IF X = 1 GO TO DONE-PARA ELSE MOVE 1 TO Y.\n           GO TO A-PARA B-PARA DEPENDING ON CODE-X.\n       A-PARA.\n           DISPLAY 'A'.\n       B-PARA.\n           DISPLAY 'B'.\n       DONE-PARA.\n           STOP RUN.\n";
    let r = run(&[("jumps.cbl", src)]);
    let edges = calls(&r);
    let main = edges
        .iter()
        .filter(|(s, _, c)| s.to_uppercase().contains("MAIN-PARA") && c == "go_to")
        .map(|(_, t, _)| t.to_uppercase())
        .collect::<Vec<_>>();
    for target in ["DONE-PARA", "A-PARA", "B-PARA"] {
        assert!(
            main.iter().any(|t| t.contains(target)),
            "{target}: {edges:?}"
        );
    }
    // `ELSE MOVE 1 TO Y` is the next statement, not a jump target.
    assert!(!main.iter().any(|t| t.contains("MOVE")), "{edges:?}");
}

#[test]
fn python_call_through_a_parameter_has_no_target() {
    let r = run(&[(
        "m.py",
        "def handler():\n    return 1\n\ndef run(handler):\n    return handler()\n\ndef outer(handler):\n    def inner():\n        return handler()\n    return inner\n\ndef direct():\n    return handler()\n\napply = lambda handler: handler()\n",
    )]);
    assert!(!calls_to(&r, "run()", "handler()"), "{:?}", calls(&r));
    assert!(!calls_to(&r, "inner()", "handler()"), "{:?}", calls(&r));
    assert!(calls_to(&r, "direct()", "handler()"), "{:?}", calls(&r));
}

#[test]
fn go_local_binding_shadows_a_same_named_import() {
    let r = run(&[(
        "svc/svc.go",
        "package svc\n\nimport \"log\"\n\ntype Logger struct{}\n\nfunc (l *Logger) Printf(f string) {}\n\nfunc Run() {\n\tlog := &Logger{}\n\tlog.Printf(\"x\")\n}\n",
    )]);
    assert!(calls_to(&r, "Run()", ".Printf()"), "{:?}", calls(&r));
}
