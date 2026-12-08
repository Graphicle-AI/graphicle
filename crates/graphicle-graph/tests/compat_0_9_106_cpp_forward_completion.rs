// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_forward_receiver_completion.py,
// tests/test_cpp_anonymous_namespace_receivers.py
//! A field's forward-declared type is completed by a definition the call
//! site includes (Graphify 0.9.106, 8bc5d1a7, bacb40c1, 0bea08b2), and
//! lexical lookup keeps named parents across an unnamed namespace without
//! naming anonymous types (a0e5ad6f).
mod cpp_support;
use cpp_support::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const WORKER: &str = "struct Worker { void Run(); };";

/// `_extract`: `client.hpp`, `worker.hpp`, `use.cpp`, then the extras.
fn ex(
    c: &Corpus,
    client: &str,
    caller: &str,
    worker: &str,
    extra: &[(&str, &str)],
) -> (Vec<std::path::PathBuf>, Value) {
    let mut files = vec![
        ("client.hpp", client),
        ("worker.hpp", worker),
        ("use.cpp", caller),
    ];
    files.extend(extra.iter().copied());
    c.run(&files)
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

/// The files of the `.Run()` targets `Tick()` calls.
fn run_files(result: &Value) -> BTreeSet<String> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && nodes[e["source"].as_str().unwrap()]["label"] == "Tick()"
                && nodes[e["target"].as_str().unwrap()]["label"] == ".Run()"
        })
        .map(|e| {
            nodes[e["target"].as_str().unwrap()]["source_file"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn files(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn forward_field_type_is_completed_at_the_call_site() {
    for (declaration, expression) in [
        ("Worker* worker;", "c.worker->Run()"),
        ("Worker& worker;", "c.worker.Run()"),
        ("using Target = Worker*; Target worker;", "c.worker->Run()"),
        ("std::unique_ptr<Worker> worker;", "c.worker->Run()"),
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!("#include <memory>\nstruct Worker; struct Client {{ {declaration} }};"),
            &format!(
                "\n#include \"client.hpp\"\n#include \"worker.hpp\"\nvoid Tick(Client& c) {{ {expression}; }}\n"
            ),
            WORKER,
            &[],
        );
        assert_eq!(run_files(&result), files(&["worker.hpp"]), "{declaration}");
    }
}

#[test]
fn call_site_alias_does_not_change_a_field_alias() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; using Target = Worker*; struct Client { Target worker; };",
        "\n#include \"client.hpp\"\n#include \"worker.hpp\"\nstruct Other { void Run(); };\nvoid Tick(Client& c) { using Target = Other*; c.worker->Run(); }\n",
        WORKER,
        &[],
    );
    assert_eq!(run_files(&result), files(&["worker.hpp"]));
}

#[test]
fn completion_does_not_guess_unknown_or_ambiguous_types() {
    for (client, includes, extra) in [
        (
            "struct Worker; struct Client { Worker* worker; };",
            "#include \"client.hpp\"",
            vec![],
        ),
        (
            "struct Client { Worker* worker; };",
            "#include \"client.hpp\"\n#include \"worker.hpp\"",
            vec![],
        ),
        (
            "struct Worker; struct Client { worker* worker; };",
            "#include \"client.hpp\"\n#include \"worker.hpp\"",
            vec![],
        ),
        (
            "struct Worker; using Target = Missing*; struct Client { Target worker; };",
            "#include \"client.hpp\"\n#include \"worker.hpp\"",
            vec![],
        ),
        (
            "struct Worker; struct Client { Worker* worker; };",
            "#include \"client.hpp\"\n#include \"worker.hpp\"\n#include \"duplicate.hpp\"",
            vec![("duplicate.hpp", "struct Worker { void Run(); };")],
        ),
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            client,
            &format!("{includes}\nvoid Tick(Client& c) {{ c.worker->Run(); }}"),
            WORKER,
            &extra,
        );
        assert_eq!(run_files(&result), files(&[]), "{client} {includes}");
    }
}

#[test]
fn a_definition_in_an_unincluded_same_named_namespace_is_not_completion() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "namespace app { struct Worker; struct Client { Worker* worker; }; }",
        "\n#include \"client.hpp\"\n#include \"worker.hpp\"\nvoid Tick(app::Client& c) { c.worker->Run(); }\n",
        "namespace other { struct Worker { void Run(); }; }",
        &[],
    );
    assert_eq!(run_files(&result), files(&[]));
}

#[test]
fn a_definition_included_after_the_call_is_not_completion() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; struct Client { Worker* worker; };",
        "\n#include \"client.hpp\"\nvoid Tick(Client& c) { c.worker->Run(); }\n#include \"worker.hpp\"\n",
        WORKER,
        &[],
    );
    assert_eq!(run_files(&result), files(&[]));
}

#[test]
fn a_forward_base_is_not_completed_after_the_derived_declaration() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; struct Client : Worker {};",
        "\n#include \"client.hpp\"\n#include \"worker.hpp\"\nvoid Tick(Client& c) { c.Run(); }\n",
        WORKER,
        &[],
    );
    assert_eq!(run_files(&result), files(&[]));
}

#[test]
fn same_file_completion_respects_the_definition_position() {
    for before in [true, false] {
        let definition = "struct Worker { void Run(); };";
        let call = "void Tick(Client& c) { c.worker->Run(); }";
        let source = format!(
            "struct Worker; struct Client {{ Worker* worker; }}; {}",
            if before {
                format!("{definition}{call}")
            } else {
                format!("{call}{definition}")
            }
        );
        let c = Corpus::new();
        let (_, result) = ex(&c, "", &source, "", &[]);
        let want = if before {
            files(&["use.cpp"])
        } else {
            files(&[])
        };
        assert_eq!(run_files(&result), want, "before={before}");
    }
}

#[test]
fn same_file_duplicate_definitions_do_not_become_one_completion() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; struct Client { Worker* worker; };",
        "\n#include \"client.hpp\"\nstruct Worker { void Run() {} }; struct Worker { void Run() {} };\nvoid Tick(Client& c) { c.worker->Run(); }\n",
        "",
        &[],
    );
    assert_eq!(run_files(&result), files(&[]));
}

#[test]
fn scoped_includes_do_not_complete_a_global_forward_type() {
    for scope in ["namespace other", "struct Scope", "void IncludeOnly()"] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            "struct Worker; struct Client { Worker* worker; };",
            &format!(
                "\n#include \"client.hpp\"\n{scope} {{\n#include \"worker.hpp\"\n}};\nvoid Tick(Client& c) {{ c.worker->Run(); }}\n"
            ),
            WORKER,
            &[],
        );
        assert_eq!(run_files(&result), files(&[]), "{scope}");
    }
}

#[test]
fn a_linkage_wrapper_does_not_change_an_includes_lexical_scope() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; struct Client { Worker* worker; };",
        "\n#include \"client.hpp\"\nextern \"C\" {\n#include \"worker.hpp\"\n}\nvoid Tick(Client& c) { c.worker->Run(); }\n",
        WORKER,
        &[],
    );
    assert_eq!(run_files(&result), files(&["worker.hpp"]));
}

#[test]
fn a_namespace_injected_definition_does_not_complete_an_outer_type() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Worker; struct Client { Worker* worker; };",
        "\n#include \"client.hpp\"\nnamespace other {\n#include \"worker.hpp\"\nvoid Tick(Client& c) { c.worker->Run(); }\n}\n",
        WORKER,
        &[],
    );
    assert_eq!(run_files(&result), files(&[]));
}

#[test]
fn base_alias_completion_stops_at_the_base_specifier() {
    for before in [true, false] {
        let definition = "struct Worker { void Run(); };";
        let derived = "struct Client : Parent {};";
        let client = format!(
            "struct Worker; using Parent = Worker; {}",
            if before {
                format!("{definition}{derived}")
            } else {
                format!("{derived}{definition}")
            }
        );
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &client,
            "\n#include \"client.hpp\"\nvoid Tick(Client& c) { c.Run(); }\n",
            "",
            &[],
        );
        let want = if before {
            files(&["client.hpp"])
        } else {
            files(&[])
        };
        assert_eq!(run_files(&result), want, "before={before}");
    }
}

#[test]
fn persisted_forward_field_facts_use_the_changed_callers_includes() {
    let c = Corpus::new();
    let (paths, original) = ex(
        &c,
        "struct Worker; struct Client { Worker* worker; };",
        "\n#include \"client.hpp\"\n#include \"worker.hpp\"\nvoid Tick(Client& c) { c.worker->Run(); }\n",
        WORKER,
        &[],
    );
    let caller = &paths[2];
    let text = fs::read_to_string(caller).unwrap();
    fs::write(caller, format!("{text}\n// edit\n")).unwrap();
    let (nodes, edges) = context(&original, "use.cpp");
    let fresh = c.extract_with_context(std::slice::from_ref(caller), nodes, edges);
    let mut all = original["nodes"].as_array().unwrap().clone();
    all.extend(fresh["nodes"].as_array().unwrap().iter().cloned());
    let combined = serde_json::json!({"nodes": all, "edges": fresh["edges"]});
    assert_eq!(run_files(&combined), files(&["worker.hpp"]));
}

// test_cpp_anonymous_namespace_receivers.py

const HEADER: &str = "\nnamespace app {\nstruct Worker { void Run(); static void StaticRun(); };\nstruct Client { Worker* worker; };\n}\n";

fn anon(body: &str, header: &str) -> Value {
    let c = Corpus::new();
    let header_path = c.write("types.hpp", header);
    let use_path = c.write("use.cpp", &format!("#include \"types.hpp\"\n{body}"));
    c.extract(&[header_path, use_path])
}

/// (label, file) of each target `Tick()` calls.
fn tick_calls(result: &Value) -> BTreeSet<(String, String)> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && nodes[e["source"].as_str().unwrap()]["label"] == "Tick()"
        })
        .map(|e| {
            let t = &nodes[e["target"].as_str().unwrap()];
            (
                t["label"].as_str().unwrap().to_string(),
                t["source_file"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn hit(label: &str) -> BTreeSet<(String, String)> {
    BTreeSet::from([(label.to_string(), "types.hpp".to_string())])
}

#[test]
fn named_parent_lookup_survives_an_anonymous_namespace() {
    for (body, label) in [
        ("void Tick(Client& c) { c.worker->Run(); }", ".Run()"),
        ("void Tick() { Worker::StaticRun(); }", ".StaticRun()"),
        ("void Tick(app::Client& c) { c.worker->Run(); }", ".Run()"),
    ] {
        let result = anon(
            &format!("namespace app {{ namespace {{ {body} }} }}"),
            HEADER,
        );
        assert_eq!(tick_calls(&result), hit(label), "{body}");
    }
}

#[test]
fn anonymous_declarations_block_outer_receiver_types() {
    for declaration in [
        "struct Client;",
        "struct Client { Worker* worker; };",
        "using Client = Missing;",
    ] {
        let result = anon(
            &format!(
                "\nnamespace app {{ namespace {{\n{declaration}\nvoid Tick(Client& c) {{ c.worker->Run(); }}\n}} }}\n"
            ),
            HEADER,
        );
        assert_eq!(tick_calls(&result), BTreeSet::new(), "{declaration}");
    }
}

#[test]
fn reopened_anonymous_namespaces_share_shadowing() {
    let result = anon(
        "\nnamespace app {\nnamespace { struct Client; }\nnamespace { void Tick(Client& c) { c.worker->Run(); } }\n}\n",
        HEADER,
    );
    assert_eq!(tick_calls(&result), BTreeSet::new());
}

#[test]
fn an_anonymous_type_blocks_an_outer_static_receiver() {
    let result = anon(
        "\nnamespace app { namespace {\nstruct Worker;\nvoid Tick() { Worker::StaticRun(); }\n} }\n",
        HEADER,
    );
    assert_eq!(tick_calls(&result), BTreeSet::new());
}

#[test]
fn anonymous_class_identities_remain_unknown() {
    let result = anon(
        "\nnamespace app { namespace {\nstruct Local { void Run(); };\nvoid Tick(Local& c) { c.Run(); }\n} }\n",
        HEADER,
    );
    assert_eq!(tick_calls(&result), BTreeSet::new());
    assert!(
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["label"] == "Local")
            .all(|n| n["_cpp_qualified"].as_str().is_none_or(str::is_empty))
    );
}

#[test]
fn a_later_member_alias_in_an_anonymous_class_scope_blocks_outer_lookup() {
    let result = anon(
        "\nnamespace app { namespace {\nstruct Local { void Tick() { Client c; c.worker->Run(); } using Client = Missing; };\n} }\n",
        HEADER,
    );
    let nodes = nodes(&result);
    assert!(!result["edges"].as_array().unwrap().iter().any(|e| {
        e["relation"] == "calls" && nodes[e["source"].as_str().unwrap()]["label"] == ".Tick()"
    }));
}

#[test]
fn anonymous_aliases_block_outer_fallthrough_after_the_wrapper() {
    for nested in [false, true] {
        let mut declaration = "namespace { using Client = Other; }".to_string();
        if nested {
            declaration = format!("namespace {{ {declaration} }}");
        }
        let result = anon(
            &format!(
                "namespace app {{ {declaration} void Tick(Client& c) {{ c.worker->Run(); }} }}"
            ),
            "\nstruct Worker { void Run(); }; struct OtherWorker { void Run(); };\nstruct Client { Worker* worker; }; struct Other { OtherWorker* worker; };\n",
        );
        assert_eq!(tick_calls(&result), BTreeSet::new(), "nested={nested}");
    }
}

#[test]
fn qualified_parent_access_bypasses_anonymous_alias_barriers() {
    let result = anon(
        "\nnamespace app { namespace {\nusing Client = Missing;\nvoid Tick(::app::Client& c) { c.worker->Run(); }\n} }\n",
        HEADER,
    );
    assert_eq!(tick_calls(&result), hit(".Run()"));
}
