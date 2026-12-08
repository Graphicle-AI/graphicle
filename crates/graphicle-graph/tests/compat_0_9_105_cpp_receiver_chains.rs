// Adapted from Graphify 0.9.105 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_receiver_chains.py
//! Declared C++ receiver chains resolve without guessing by method name
//! (Graphify 0.9.105, ae55b5b2).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const HEADER: &str = r#"
#include <memory>
namespace app {
struct Direct { void Execute() {} };
struct Smart { void Execute() {} };
struct ValueClient { Direct actions; };
struct SmartClient { std::unique_ptr<Smart> actions; };
struct SharedClient { std::shared_ptr<Smart> actions; };
struct RawClient { Smart* actions; };
struct Outer { SmartClient client; };
}
"#;

fn options(root: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.join("cache")),
        parallel: false,
        ..Default::default()
    }
}

fn write(root: &Path, source: &str, header: &str) -> Vec<PathBuf> {
    let paths = vec![root.join("types.hpp"), root.join("use.cpp")];
    fs::write(&paths[0], header).unwrap();
    fs::write(&paths[1], format!("#include \"types.hpp\"\n{source}")).unwrap();
    paths
}

fn run(root: &Path, source: &str, header: &str, reverse: bool) -> (Vec<PathBuf>, Value) {
    let paths = write(root, source, header);
    let order = if reverse {
        paths.iter().rev().cloned().collect::<Vec<_>>()
    } else {
        paths.clone()
    };
    let result = extract(&order, &options(root)).unwrap();
    (paths, result)
}

type Call = (Option<String>, String, String);

/// `_calls`: (owner's `_cpp_qualified`, callee label, confidence) of each
/// call from `caller`.
fn calls(result: &Value, caller: &str) -> Vec<Call> {
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    let edges = result["edges"].as_array().unwrap();
    let mut owners = BTreeMap::new();
    for e in edges {
        if matches!(e["relation"].as_str(), Some("method" | "defines")) {
            owners.insert(
                e["target"].as_str().unwrap().to_string(),
                nodes[e["source"].as_str().unwrap()]["_cpp_qualified"]
                    .as_str()
                    .map(str::to_string),
            );
        }
    }
    edges
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && nodes[e["source"].as_str().unwrap()]["label"] == caller
        })
        .map(|e| {
            let target = e["target"].as_str().unwrap();
            (
                owners.get(target).cloned().flatten(),
                nodes[target]["label"].as_str().unwrap().to_string(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn call(owner: &str, label: &str) -> Call {
    (Some(owner.into()), label.into(), "INFERRED".into())
}

#[test]
fn split_header_chains() {
    for reverse in [false, true] {
        for (parameter, expression, owner) in [
            ("app::Direct& x", "x.Execute()", "app::Direct"),
            (
                "std::unique_ptr<app::Smart>& x",
                "x->Execute()",
                "app::Smart",
            ),
            ("app::ValueClient& x", "x.actions.Execute()", "app::Direct"),
            ("app::SmartClient& x", "x.actions->Execute()", "app::Smart"),
            (
                "app::SharedClient* x",
                "x->actions->Execute()",
                "app::Smart",
            ),
            ("app::RawClient& x", "(x).actions->Execute()", "app::Smart"),
            ("app::Outer& x", "x.client.actions->Execute()", "app::Smart"),
            (
                "app::SmartClient& x",
                "([&] { x.actions->Execute(); })()",
                "app::Smart",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (paths, result) = run(
                &root,
                &format!("void Run({parameter}) {{ {expression}; }}"),
                HEADER,
                reverse,
            );
            assert_eq!(
                calls(&result, "Run()"),
                vec![call(owner, ".Execute()")],
                "{expression} reverse={reverse}"
            );
            let cached = extract(&paths, &options(&root)).unwrap();
            assert_eq!(calls(&cached, "Run()"), calls(&result, "Run()"));
        }
    }
}

#[test]
fn scope_and_same_named_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (_, result) = run(
        &root,
        r#"
void Run(app::SmartClient& x) {
    { app::ValueClient x; x.actions.Execute(); }
    ([&](app::ValueClient& x) { x.actions.Execute(); })(*(app::ValueClient*)nullptr);
    x.actions->Execute();
}
void Other(app::ValueClient& x) { x.actions.Execute(); }
"#,
        HEADER,
        false,
    );
    assert_eq!(
        calls(&result, "Run()").into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            call("app::Direct", ".Execute()"),
            call("app::Smart", ".Execute()")
        ])
    );
    assert_eq!(
        calls(&result, "Other()"),
        vec![call("app::Direct", ".Execute()")]
    );
}

#[test]
fn unsupported_or_shadowed_receivers_do_not_guess() {
    for body in [
        "{ auto x = unknown(); x.actions->Execute(); }",
        "([&](auto& x) { x.actions->Execute(); })(unknown());",
        "([x = unknown()] { x.actions->Execute(); })();",
        "{ std::vector<app::SmartClient> x; x.actions->Execute(); }",
        "{ UnresolvedAlias x; x.actions->Execute(); }",
        "x.missing->Execute();",
        // Dot accesses the wrapper, not its pointee.
        "x.actions.Execute();",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (_, result) = run(
            &root,
            &format!("void Run(app::SmartClient& x) {{ {body} }}"),
            HEADER,
            false,
        );
        assert_eq!(calls(&result, "Run()"), vec![], "{body}");
    }
}

#[test]
fn namespace_ambiguity_does_not_pick_a_same_named_class() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let header =
        format!("{HEADER}\nnamespace other {{ struct SmartClient {{ app::Direct actions; }}; }}");
    let (_, result) = run(
        &root,
        "void Run(SmartClient& x) { x.actions->Execute(); }",
        &header,
        false,
    );
    assert_eq!(calls(&result, "Run()"), vec![]);
}

#[test]
fn inner_binding_is_the_only_target() {
    for body in [
        "([&](app::ValueClient& x) { x.actions.Execute(); })(*(app::ValueClient*)nullptr);",
        "{ app::ValueClient x; x.actions.Execute(); }",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (_, result) = run(
            &root,
            &format!("void Run(app::SmartClient& x) {{ {body} }}"),
            HEADER,
            false,
        );
        assert_eq!(
            calls(&result, "Run()"),
            vec![call("app::Direct", ".Execute()")],
            "{body}"
        );
    }
}

#[test]
fn same_file_and_case_collisions_do_not_guess() {
    for expression in [
        "unknown().actions->Execute()",
        "x.missing->Execute()",
        "x.actions->execute()",
        "x.actions.Execute()",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (_, result) = run(
            &root,
            &format!("{HEADER}\nvoid Run(app::SmartClient& x) {{ {expression}; }}"),
            "",
            false,
        );
        assert_eq!(calls(&result, "Run()"), vec![], "{expression}");
    }
}

#[test]
fn lowercase_smart_pointer_type_uses_the_declared_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (_, result) = run(
        &root,
        "\nstruct action { void Execute() {} };\nvoid Run(std::unique_ptr<action>& x) { x->Execute(); }\n",
        "",
        false,
    );
    assert_eq!(calls(&result, "Run()"), vec![call("action", ".Execute()")]);
}

#[test]
fn explicit_this_chain_and_implicit_field() {
    for expression in [
        "this->client.actions->Execute()",
        "client.actions->Execute()",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let header = format!("{HEADER}\nstruct Holder {{ app::SmartClient client; void Run(); }};");
        let (_, result) = run(
            &root,
            &format!("void Holder::Run() {{ {expression}; }}"),
            &header,
            false,
        );
        assert_eq!(
            calls(&result, ".Run()"),
            vec![call("app::Smart", ".Execute()")],
            "{expression}"
        );
    }
}

#[test]
fn forward_declaration_is_not_a_competing_definition() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (paths, _) = run(
        &root,
        "void Run(app::SmartClient& x) { x.actions->Execute(); }",
        HEADER,
        false,
    );
    let forward = root.join("forward.hpp");
    fs::write(&forward, "namespace app { struct Smart; }").unwrap();
    let mut all = vec![forward];
    all.extend(paths);
    let result = extract(&all, &options(&root)).unwrap();
    assert_eq!(
        calls(&result, "Run()"),
        vec![call("app::Smart", ".Execute()")]
    );
}

#[test]
fn unsupported_pointer_wrappers_do_not_unwrap() {
    for wrapper in [
        "std::weak_ptr<app::Smart>",
        "CustomPtr<app::Smart>",
        "std::unique_ptr<app::Smart[]>",
        "std::unique_ptr<app::Smart, CustomDeleter>",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (_, result) = run(
            &root,
            &format!("void Run({wrapper}& x) {{ x->Execute(); }}"),
            HEADER,
            false,
        );
        assert_eq!(calls(&result, "Run()"), vec![], "{wrapper}");
    }
}

#[test]
fn incremental_caller_uses_persisted_header_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (paths, result) = run(
        &root,
        "void Run(app::SmartClient& x) { x.actions->Execute(); }",
        HEADER,
        false,
    );
    let text = fs::read_to_string(&paths[1]).unwrap();
    fs::write(&paths[1], format!("{text}\n// caller edit\n")).unwrap();
    let nodes = result["nodes"].as_array().unwrap();
    let edges = result["edges"].as_array().unwrap();
    let fresh = extract(
        &paths[1..],
        &ExtractOptions {
            resolution_context_nodes: nodes
                .iter()
                .filter(|n| n["source_file"] != "use.cpp")
                .cloned()
                .collect(),
            resolution_context_edges: edges
                .iter()
                .filter(|e| e["source_file"] != "use.cpp")
                .cloned()
                .collect(),
            ..options(&root)
        },
    )
    .unwrap();
    let mut combined_nodes = nodes.clone();
    combined_nodes.extend(fresh["nodes"].as_array().unwrap().iter().cloned());
    let mut combined_edges = edges
        .iter()
        .filter(|e| matches!(e["relation"].as_str(), Some("method" | "defines")))
        .cloned()
        .collect::<Vec<_>>();
    combined_edges.extend(fresh["edges"].as_array().unwrap().iter().cloned());
    let combined = serde_json::json!({"nodes": combined_nodes, "edges": combined_edges});
    assert_eq!(
        calls(&combined, "Run()"),
        vec![call("app::Smart", ".Execute()")]
    );
    assert!(
        !fresh["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["source_file"] == "types.hpp")
    );
}
