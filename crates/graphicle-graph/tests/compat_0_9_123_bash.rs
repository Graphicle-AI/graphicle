// Adapted from Graphify 0.9.123 (27ed7104 #5573, e9c1219f #5561, a2cb6088
// #5572, 78ccb162 #5560, 996b92c4 #5562, ffc38121, 4c8f0c76, 8b196afa
// #5575), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_extract.py
//! Bash: script calls through the script-dir idiom, tracked folders and
//! shell shebangs; `$(fn)` in arguments and tests; calls after a keyword;
//! nested functions defined by their file.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::bash::extract_bash;
use graphicle::ids::make_id;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn labels(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn edges(result: &Value) -> &Vec<Value> {
    result["edges"].as_array().unwrap()
}

fn source_targets(result: &Value) -> Vec<PathBuf> {
    result["bash_sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| fs::canonicalize(s["target_path"].as_str().unwrap()).unwrap())
        .collect()
}

#[test]
fn script_invocation_in_own_folder_via_dirname() {
    for command in [
        "\"$(dirname \"$0\")/helpers.sh\" --flag",
        "bash \"$(dirname \"$0\")/helpers.sh\" build",
        "\"$(dirname \"${BASH_SOURCE[0]}\")/helpers.sh\"",
    ] {
        let (_dir, root) = tmp();
        let helpers = root.join("helpers.sh");
        fs::write(&helpers, "#!/bin/bash\necho helper\n").unwrap();
        let script = root.join("deploy.sh");
        fs::write(&script, format!("#!/bin/bash\n{command}\n")).unwrap();
        let result = extract_bash(&script).unwrap();
        let targets: Vec<&str> = edges(&result)
            .iter()
            .filter(|e| e["relation"] == "calls" && e["context"] == "script_invocation")
            .map(|e| e["target"].as_str().unwrap())
            .collect();
        let expected = make_id([helpers.to_string_lossy().as_ref()]) + "__entry";
        assert_eq!(targets, [expected.as_str()], "{command}");
    }
}

#[test]
fn dirname_invocation_with_dotdot_not_followed() {
    let (_dir, root) = tmp();
    fs::write(root.join("helpers.sh"), "#!/bin/bash\necho helper\n").unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    let script = root.join("bin/deploy.sh");
    fs::write(
        &script,
        "#!/bin/bash\n\"$(dirname \"$0\")/../helpers.sh\"\n",
    )
    .unwrap();
    let result = extract_bash(&script).unwrap();
    assert!(
        !edges(&result)
            .iter()
            .any(|e| e["context"] == "script_invocation")
    );
}

#[test]
fn invocations_use_tracked_dir_and_shell_shebang() {
    let (_dir, root) = tmp();
    fs::create_dir(root.join("bin")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    let job = root.join("lib/job.sh");
    let helper = root.join("bin/helper");
    let script = root.join("bin/tool");
    fs::write(&job, "echo job\n").unwrap();
    fs::write(&helper, "#!/usr/bin/env bash\necho helper\n").unwrap();
    fs::write(root.join("bin/other"), "#!/usr/bin/env python\n").unwrap();
    fs::write(
        &script,
        "#!/bin/sh\nROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\n\
         bash \"$ROOT/lib/job.sh\" build\n\
         \"${ROOT}/bin/helper\" --flag\n\
         ./helper\n\
         \"$ROOT/bin/other\"\n\
         helper\n\
         bash helper\n\
         '$ROOT/bin/helper'\n",
    )
    .unwrap();
    let graph = extract(
        &[script, job, helper],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let labels = labels(&graph);
    let mut calls: Vec<(String, String, String)> = edges(&graph)
        .iter()
        .filter(|e| e["context"] == "script_invocation")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    calls.sort();
    let expected = [
        ("tool script", "helper script", "L4"),
        ("tool script", "helper script", "L5"),
        ("tool script", "job.sh script", "L3"),
    ];
    assert_eq!(
        calls,
        expected
            .iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn command_substitution_in_argument_or_test_emits_call() {
    let (_dir, root) = tmp();
    let script = root.join("a.sh");
    fs::write(
        &script,
        "#!/usr/bin/env bash\n\
         helper() { echo ok; }\n\
         arg()     { echo \"at $(helper)\"; }\n\
         flag()    { jq -n --arg t \"$(helper)\" '$t'; }\n\
         test1()   { [ \"$(helper)\" != \"\" ] && echo ok; }\n\
         test2()   { [[ $(helper) == ok ]]; }\n",
    )
    .unwrap();
    let result = extract_bash(&script).unwrap();
    let labels = labels(&result);
    let pairs: Vec<(String, String)> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let l = |k: &str| {
                let id = e[k].as_str().unwrap();
                labels.get(id).cloned().unwrap_or_else(|| id.to_string())
            };
            (l("source"), l("target"))
        })
        .collect();
    for caller in ["arg()", "flag()", "test1()", "test2()"] {
        assert!(
            pairs.contains(&(caller.to_string(), "helper()".to_string())),
            "{caller}: {pairs:?}"
        );
    }
}

#[test]
fn nested_function_defined_by_its_file() {
    let (_dir, root) = tmp();
    let script = root.join("outer.sh");
    fs::write(
        &script,
        "outer() {\n  inner() { echo hello; }\n  inner\n}\n",
    )
    .unwrap();
    let result = extract_bash(&script).unwrap();
    let ids: BTreeMap<String, String> = labels(&result).into_iter().map(|(k, v)| (v, k)).collect();
    let pairs: Vec<(String, String, String)> = edges(&result)
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["relation"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let has = |a: &str, b: &str, r: &str| {
        pairs.contains(&(ids[a].clone(), ids[b].clone(), r.to_string()))
    };
    assert!(has("outer.sh", "inner()", "defines"), "{pairs:?}");
    assert!(has("outer()", "inner()", "calls"), "{pairs:?}");
    assert!(!has("outer()", "inner()", "defines"), "{pairs:?}");
}

#[test]
fn call_after_keyword_following_assignments_recorded() {
    let (_dir, root) = tmp();
    let script = root.join("tool.sh");
    fs::write(
        &script,
        "#!/usr/bin/env bash\n\
         ok() { [ -n \"$1\" ]; }\n\
         main() {\n\
         \x20 if [ -z \"${1:-}\" ]; then\n\
         \x20   v=a w=\"$(echo b)\"\n\
         \x20 elif ok \"$1\"; then\n\
         \x20   echo \"$v$w\"\n\
         \x20 fi\n\
         }\n",
    )
    .unwrap();
    let result = extract_bash(&script).unwrap();
    let by_label: BTreeMap<String, String> = labels(&result)
        .into_iter()
        .map(|(k, v)| (v.trim_end_matches("()").to_string(), k))
        .collect();
    assert!(
        edges(&result).iter().any(|e| e["relation"] == "calls"
            && e["source"] == by_label["main"].as_str()
            && e["target"] == by_label["ok"].as_str()),
        "{:?}",
        edges(&result)
    );
    for call in result["raw_calls"].as_array().unwrap() {
        let callee = call["callee"].as_str().unwrap();
        assert!(
            !["if", "then", "elif", "else", "do", "while", "until"].contains(&callee),
            "{callee}"
        );
    }
}

fn tool(root: &Path, body: &str) -> Value {
    fs::create_dir_all(root.join("bin")).unwrap();
    let script = root.join("bin/tool");
    fs::write(&script, format!("#!/usr/bin/env bash\n{body}")).unwrap();
    extract_bash(&script).unwrap()
}

#[test]
fn var_source_script_dir_idiom_keeps_literal_suffix() {
    let (_dir, root) = tmp();
    fs::create_dir_all(root.join("lib/x")).unwrap();
    fs::write(root.join("lib/x/greet.sh"), "greet() { echo hello; }\n").unwrap();
    let result = tool(
        &root,
        "LIB=\"$(cd \"$(dirname \"$0\")/..\" && pwd)/lib/x\"\n. \"$LIB/greet.sh\"\nmain() { greet; }\nmain\n",
    );
    assert!(
        source_targets(&result).contains(&root.join("lib/x/greet.sh")),
        "{result}"
    );
}

#[test]
fn var_source_script_dir_idiom_dotdot_suffix_ignored() {
    let (_dir, root) = tmp();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(root.join("lib/y.sh"), "y() { :; }\n").unwrap();
    let result = tool(
        &root,
        "LIB=\"$(cd \"$(dirname \"$0\")/..\" && pwd)/../outside\"\n. \"$LIB/lib/y.sh\"\n",
    );
    assert!(
        source_targets(&result).contains(&root.join("lib/y.sh")),
        "{result}"
    );
}

#[test]
fn source_inline_script_dir_idiom() {
    let (_dir, root) = tmp();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(
        root.join("lib/greet.sh"),
        "greet() { echo \"hello $1\"; }\n",
    )
    .unwrap();
    let result = tool(
        &root,
        ". \"$(cd \"$(dirname \"$0\")/..\" && pwd)/lib/greet.sh\"\nmain() { greet world; }\nmain\n",
    );
    let greet = root.join("lib/greet.sh");
    assert!(source_targets(&result).contains(&greet), "{result}");
    assert!(edges(&result).iter().any(|e| {
        e["relation"] == "imports_from"
            && e["target_file"]
                .as_str()
                .is_some_and(|t| fs::canonicalize(t).ok() == Some(greet.clone()))
    }));
}

#[test]
fn source_inline_script_dir_idiom_rejects_traversal() {
    let (_dir, root) = tmp();
    fs::write(root.join("secret.sh"), "s() { :; }\n").unwrap();
    let base = root.join("a");
    let result = tool(
        &base,
        ". \"$(cd \"$(dirname \"$0\")/..\" && pwd)/../secret.sh\"\n",
    );
    assert!(
        result["bash_sources"].as_array().unwrap().is_empty(),
        "{result}"
    );
}
