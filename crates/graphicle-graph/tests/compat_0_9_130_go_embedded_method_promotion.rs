// Adapted from Graphify 0.9.130 (80c860ea, #6031), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_go_embedded_method_promotion.py
//! A Go member call resolves to a method promoted from an embedded type, by
//! the selector rule: the shallowest depth, exactly one method there, a
//! field of the same name hides it, and a type outside the corpus above the
//! match blocks it. An incremental rebuild of the caller keeps the call.
use graphicle::api::{ExtractOptions, extract};
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const BASE: &str = "package svc\n\ntype Base struct{}\n\nfunc (b *Base) Log(msg string) {}\n";

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

/// `Owner.method` of every call made from a `Run`.
fn targets(files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (rel, body) in files {
        write(&root, rel, body);
    }
    let paths: Vec<_> = files.iter().map(|(rel, _)| root.join(rel)).collect();
    let r = extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let label: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let edges = r["edges"].as_array().unwrap();
    let owner: BTreeMap<&str, &str> = edges
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap_or(""),
                label
                    .get(e["source"].as_str().unwrap_or(""))
                    .copied()
                    .unwrap_or("?"),
            )
        })
        .collect();
    let mut out: Vec<String> = edges
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && label.contains_key(e["target"].as_str().unwrap_or(""))
                && label
                    .get(e["source"].as_str().unwrap_or(""))
                    .is_some_and(|l| l.ends_with("Run()"))
        })
        .map(|e| {
            let t = e["target"].as_str().unwrap();
            format!(
                "{}{}",
                owner.get(t).copied().unwrap_or("?"),
                label[t].strip_suffix("()").unwrap_or(label[t])
            )
        })
        .collect();
    out.sort();
    out
}

fn run(type_decl: &str, call: &str) -> String {
    format!("package svc\n\n{type_decl}\n\nfunc (s *S) Run() {{ {call} }}\n")
}

#[test]
fn a_method_of_an_embedded_struct_is_promoted() {
    for embed in ["Base", "*Base"] {
        let s = run(&format!("type S struct{{ {embed} }}"), "s.Log(\"x\")");
        assert_eq!(
            targets(&[("svc/base.go", BASE), ("svc/s.go", s.as_str())]),
            vec!["Base.Log"],
            "{embed}"
        );
    }
}

#[test]
fn a_method_promoted_from_another_package_resolves_there() {
    assert_eq!(
        targets(&[
            ("go.mod", "module example.com/demo\n\ngo 1.22\n"),
            (
                "util/counter.go",
                "package util\n\ntype Counter struct{ n int }\n\nfunc (c *Counter) Inc() { c.n++ }\n"
            ),
            (
                "svc/s.go",
                "package svc\n\nimport \"example.com/demo/util\"\n\ntype S struct{ util.Counter }\n\nfunc (s *S) Run() { s.Inc() }\n"
            ),
        ]),
        vec!["Counter.Inc"]
    );
}

#[test]
fn a_method_two_embeddings_deep_is_promoted() {
    let base = format!("{BASE}\ntype Mid struct{{ Base }}\n");
    let s = run("type S struct{ Mid }", "s.Log(\"x\")");
    assert_eq!(
        targets(&[("svc/base.go", base.as_str()), ("svc/s.go", s.as_str())]),
        vec!["Base.Log"]
    );
}

#[test]
fn a_method_of_an_embedded_interface_is_promoted() {
    assert_eq!(
        targets(&[
            (
                "svc/io.go",
                "package svc\n\ntype Reader interface{ Read() }\ntype Writer interface{ Write() }\ntype ReadWriter interface {\n\tReader\n\tWriter\n}\n"
            ),
            (
                "svc/s.go",
                "package svc\n\nfunc Run(rw ReadWriter) { rw.Read() }\n"
            ),
        ]),
        vec!["Reader.Read"]
    );
}

#[test]
fn the_types_own_method_wins_over_a_promoted_one() {
    let s = run(
        "type S struct{ Base }\n\nfunc (s *S) Log(msg string) {}",
        "s.Log(\"x\")",
    );
    assert_eq!(
        targets(&[("svc/base.go", BASE), ("svc/s.go", s.as_str())]),
        vec!["S.Log"]
    );
}

#[test]
fn the_shallowest_promoted_method_wins() {
    let base = format!("{BASE}\ntype Mid struct{{ Base }}\n\nfunc (m Mid) Log(msg string) {{}}\n");
    let s = run("type S struct{ Mid }", "s.Log(\"x\")");
    assert_eq!(
        targets(&[("svc/base.go", base.as_str()), ("svc/s.go", s.as_str())]),
        vec!["Mid.Log"]
    );
}

#[test]
fn an_ambiguous_or_hidden_promotion_stays_unresolved() {
    for type_decl in [
        // Two embeds define Log at the same depth.
        "type Other struct{}\n\nfunc (Other) Log(msg string) {}\n\ntype S struct {\n\tBase\n\tOther\n}",
        // The same type reached by two paths at one depth.
        "type L1 struct{ Base }\ntype L2 struct{ Base }\ntype S struct {\n\tL1\n\tL2\n}",
        // A field of the same name hides the promoted method.
        "type S struct {\n\tBase\n\tLog func(string)\n}",
        // A local struct of the same name in a func literal does not replace S's fields.
        "var f = func() {\n\ttype S struct{ n int }\n}\n\ntype S struct {\n\tBase\n\tLog func(string)\n}",
        // An embedded type is itself a field named after the type.
        "type Log func(string)\n\ntype S struct {\n\tBase\n\tLog\n}",
        "type Log func(string)\n\ntype S struct {\n\tBase\n\t*Log\n}",
        // A generic one too, without its type arguments.
        "type Log[T any] func(T)\n\ntype S struct {\n\tBase\n\tLog[string]\n}",
        // A field one level down hides it too, shallower than the method.
        "type Mid struct {\n\tInner\n\tLog func(string)\n}\ntype Inner struct{ Base }\ntype S struct{ Mid }",
    ] {
        let s = run(type_decl, "s.Log(\"x\")");
        assert_eq!(
            targets(&[("svc/base.go", BASE), ("svc/s.go", s.as_str())]),
            Vec::<String>::new(),
            "{type_decl}"
        );
    }
}

#[test]
fn an_outside_type_beside_the_match_does_not_block_it() {
    assert_eq!(
        targets(&[
            ("svc/base.go", BASE),
            (
                "svc/s.go",
                "package svc\n\nimport \"sync\"\n\ntype S struct {\n\tsync.Mutex\n\tBase\n}\n\nfunc (s *S) Run() { s.Log(\"x\") }\n"
            ),
        ]),
        vec!["Base.Log"]
    );
}

#[test]
fn an_outside_type_above_the_match_blocks_it() {
    let base = format!("{BASE}\ntype Mid struct{{ Base }}\n");
    assert_eq!(
        targets(&[
            ("svc/base.go", base.as_str()),
            (
                "svc/s.go",
                "package svc\n\nimport \"bufio\"\n\ntype S struct {\n\t*bufio.Writer\n\tMid\n}\n\nfunc (s *S) Run() { s.Log(\"x\") }\n"
            ),
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn an_embedding_cycle_terminates() {
    let s = run("type S struct{ *T }\ntype T struct{ *S }", "s.Missing()");
    assert_eq!(targets(&[("svc/s.go", s.as_str())]), Vec::<String>::new());
}

/// Only the caller changes; the structs' `embeds` edges and field names come
/// back from graph.json, so the promoted call still resolves and the hiding
/// field still hides. A `_test.go` caller keeps its own copy of the struct's
/// node, without them.
#[test]
fn an_incremental_rebuild_of_the_caller_keeps_the_promoted_call() {
    for caller in ["svc/run.go", "svc/run_test.go"] {
        for update in ["cli", "watch"] {
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().canonicalize().unwrap().join("proj");
            let types = format!(
                "{BASE}\ntype S struct{{ Base }}\n\ntype Hider struct {{\n\tBase\n\tLog func(string)\n}}\n"
            );
            let body = "package svc\n\nfunc (s *S) Run() { s.Log(\"x\") }\n\nfunc (h *Hider) Run() { h.Log(\"x\") }\n";
            write(&project, "svc/types.go", &types);
            write(&project, caller, body);
            let graph = project
                .join(graphicle::paths::OUT_DIR.as_str())
                .join("graph.json");
            let calls = || -> Vec<(String, String)> {
                let data: Value =
                    serde_json::from_str(&fs::read_to_string(&graph).unwrap()).unwrap();
                let links = data.get("links").or_else(|| data.get("edges")).unwrap();
                let mut v: Vec<(String, String)> = links
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["relation"] == "calls")
                    .map(|e| {
                        (
                            e["source"].as_str().unwrap().to_string(),
                            e["target"].as_str().unwrap().to_string(),
                        )
                    })
                    .collect();
                v.sort();
                v
            };
            let argv: Vec<String> = [
                "extract",
                project.to_str().unwrap(),
                "--code-only",
                "--no-cluster",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            let before = graphicle::cli::run(&argv);
            assert_eq!(before.exit_code, 0, "{}{}", before.stdout, before.stderr);
            let full = calls();
            // Hider's Log field hides Base.Log.
            assert_eq!(
                full,
                vec![("svc_s_run".to_string(), "svc_base_log".to_string())],
                "{caller} {update}"
            );
            fs::write(project.join(caller), format!("{body}// edited\n")).unwrap();
            if update == "watch" {
                let options = RebuildOptions {
                    changed_paths: Some(vec![project.join(caller)]),
                    no_cluster: true,
                    acquire_lock: false,
                    ..Default::default()
                };
                let result = watch::rebuild(&project, &options).unwrap();
                assert!(result.success, "{:?}", result.messages);
            } else {
                let after = graphicle::cli::run(&argv);
                assert_eq!(after.exit_code, 0, "{}{}", after.stdout, after.stderr);
            }
            assert_eq!(calls(), full, "{caller} {update}");
        }
    }
}
