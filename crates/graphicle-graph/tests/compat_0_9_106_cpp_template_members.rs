// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_template_members.py
//! Template syntax keeps known member ownership without guessing receivers
//! (Graphify 0.9.106: c848ea2a, 7d978cdf, 1e4077fb).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn options(root: &Path, cache: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(cache.to_path_buf()),
        parallel: false,
        ..Default::default()
    }
}

fn write(root: &Path, files: &[(&str, &str)]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            fs::write(&path, text).unwrap();
            path
        })
        .collect()
}

fn run(root: &Path, files: &[(&str, &str)]) -> Value {
    extract(&write(root, files), &options(root, root)).unwrap()
}

fn one(source: &str) -> Value {
    let (_dir, root) = tmp();
    run(&root, &[("use.cpp", source)])
}

fn by_id(result: &Value) -> BTreeMap<&str, &Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect()
}

/// `_calls`: the targets of every call from a node labelled `caller`.
fn calls<'v>(result: &'v Value, caller: &str) -> Vec<&'v Value> {
    let nodes = by_id(result);
    let callers = nodes
        .values()
        .filter(|n| n["label"] == caller)
        .map(|n| n["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && callers.contains(e["source"].as_str().unwrap()))
        .map(|e| nodes[e["target"].as_str().unwrap()])
        .collect()
}

fn labels(nodes: &[&Value]) -> Vec<String> {
    nodes
        .iter()
        .map(|n| n["label"].as_str().unwrap().to_string())
        .collect()
}

fn edges(result: &Value) -> &[Value] {
    result["edges"].as_array().unwrap()
}

#[test]
fn template_declarations_and_definitions_keep_their_class() {
    let result = one("
struct Worker {
    template<class T> void Tick();
    template<class T> T& Get();
    template<class T> void Inline() { Tick<T>(); }
};
template<class T> void Worker::Tick() {}
template<class T> T& Worker::Get() { static T value; return value; }
void Run(Worker& w) { w.Tick<int>(); }
");
    let nodes = by_id(&result);
    let owner = nodes.values().find(|n| n["label"] == "Worker").unwrap()["id"].clone();
    let members = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "method" && e["source"] == owner)
        .map(|e| nodes[e["target"].as_str().unwrap()])
        .collect::<Vec<_>>();
    assert_eq!(
        labels(&members).into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([".Tick()".into(), ".Get()".into(), ".Inline()".into()])
    );
    assert_eq!(
        members
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    assert_eq!(
        nodes
            .values()
            .filter(|n| n["label"].as_str().unwrap().contains("Tick"))
            .count(),
        1
    );
    assert_eq!(labels(&calls(&result, "Run()")), [".Tick()"]);
    assert_eq!(labels(&calls(&result, ".Inline()")), [".Tick()"]);
    assert!(
        nodes
            .values()
            .all(|n| n["source_file"].as_str().is_some_and(|s| !s.is_empty()))
    );
}

#[test]
fn explicit_template_member_call_uses_the_known_owner() {
    for expression in [
        "w.Tick<int>()",
        "w.template Tick<int>()",
        "w.Tick<Pair<int, Pair<float, double>>>()",
        "p->Tick<int>()",
        "client.worker.Tick<int>()",
        "Worker::Tick<int>()",
    ] {
        let (_dir, root) = tmp();
        let caller = format!(
            "#include \"worker.hpp\"\nvoid Run(Worker& w, Worker* p, Client& client) {{ {expression}; }}"
        );
        let result = run(
            &root,
            &[
                (
                    "worker.hpp",
                    "\nstruct Worker { template<class T> static void Tick() {} };\nstruct Client { Worker worker; };\n",
                ),
                ("use.cpp", &caller),
            ],
        );
        assert_eq!(
            labels(&calls(&result, "Run()")),
            [".Tick()"],
            "{expression}"
        );
    }
}

#[test]
fn unknown_template_receiver_never_binds_by_member_name() {
    for source in [
        "void Run() { unknown.Tick<int>(); }",
        "void Run(int& w) { w.Tick<int>(); }",
        "struct Empty {}; void Run(Empty& w) { w.Tick<int>(); }",
        "void Run() { auto w = GetWorker(); w.Tick<int>(); }",
    ] {
        let result = one(&format!(
            "\nstruct Worker {{ template<class T> void Tick() {{}} }};\ntemplate<class T> void Tick() {{}}\n{source}"
        ));
        assert!(calls(&result, "Run()").is_empty(), "{source}");
    }
}

#[test]
fn colliding_template_member_owners_remain_ambiguous() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "a.hpp",
                "struct Worker { template<class T> void Tick() {} };",
            ),
            (
                "b.hpp",
                "struct Worker { template<class T> void Tick() {} };",
            ),
            (
                "use.cpp",
                "#include \"a.hpp\"\n#include \"b.hpp\"\nvoid Run(Worker& w) { w.Tick<int>(); }",
            ),
        ],
    );
    assert!(calls(&result, "Run()").is_empty());
}

#[test]
fn world_get_component_overload_family_is_owned_and_callable() {
    let result = one("
struct World {
    template<typename T> T& GetComponent(int entity);
    template<typename T> const T& GetComponent(int entity) const;
};
template<typename T> T& World::GetComponent(int entity) { static T t; return t; }
template<typename T> const T& World::GetComponent(int entity) const { static T t; return t; }
struct Health {};
void Run(World& world) { world.GetComponent<Health>(1); }
");
    assert_eq!(labels(&calls(&result, "Run()")), [".GetComponent()"]);
    assert_eq!(
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["label"].as_str().unwrap().contains("GetComponent"))
            .count(),
        1
    );
}

#[test]
fn generic_template_owner_does_not_attach_to_an_unrelated_class() {
    let result = one("
struct Worker { template<class T> void Tick(); };
template<class T> void Other<T>::Tick() {}
void Run(Worker& w) { w.Tick<int>(); }
");
    let targets = calls(&result, "Run()");
    assert_eq!(labels(&targets), [".Tick()"]);
    assert!(!targets.iter().any(|n| n["label"] == "Other<T>::Tick()"));
}

#[test]
fn primary_template_definition_reuses_its_declared_member() {
    for (primary, parameters, arguments) in [
        ("class A", "class T", "T"),
        ("class A", "typename Value", "Value"),
        (
            "class A, class B",
            "class First, typename Second",
            "First, Second",
        ),
    ] {
        let result = one(&format!(
            "\ntemplate<{primary}> struct Box {{\n    void Run();\n    void Next();\n}};\ntemplate<{parameters}> void Box<{arguments}>::Run() {{ Next(); }}\n"
        ));
        let nodes = by_id(&result);
        let owner = nodes.values().find(|n| n["label"] == "Box").unwrap()["id"].clone();
        let run_nodes = nodes
            .values()
            .filter(|n| n["label"].as_str().unwrap().contains("Run"))
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(labels(&run_nodes), [".Run()"], "{primary}");
        assert!(edges(&result).iter().any(|e| e["source"] == owner
            && e["target"] == run_nodes[0]["id"]
            && e["relation"] == "method"));
        assert_eq!(labels(&calls(&result, ".Run()")), [".Next()"]);
        assert!(
            run_nodes
                .iter()
                .all(|n| n["source_file"].as_str().is_some_and(|s| !s.is_empty()))
        );
    }
}

#[test]
fn unproven_template_owner_keeps_its_separate_definition() {
    for (declaration, definition) in [
        (
            "template<class T> struct Box { void Run(); };",
            "template<> void Box<int>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); };",
            "template<class T> void Box<T*>::Run() {}",
        ),
        (
            "template<class T, class U> struct Box { void Run(); };",
            "template<class T, class U> void Box<U, T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); void Run(int); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void _Run(); void Run(); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); void _Run(); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { T Run(); };",
            "template<class T> T Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); };",
            "template<class T> int Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run() const; };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { template<class U> void Run(); };",
            "template<class T> template<class U> void Box<T>::Run() {}",
        ),
        (
            "struct Box { void Run(); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); }; struct Outer { struct Box { void Run(); }; };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "namespace Left { template<class T> struct Box { void Run(); }; }",
            "namespace Right { template<class T> void Box<T>::Run() {} }",
        ),
        (
            "template<class T = int> struct Box { void Run(); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class... T> struct Box { void Run(); };",
            "template<class T> void Box<T>::Run() {}",
        ),
        (
            "template<class T> struct Box { void Run(); };",
            "template<class T> requires Ready<T> void Box<T>::Run() {}",
        ),
    ] {
        let (_dir, root) = tmp();
        let result = run(
            &root,
            &[("box.cpp", &format!("{declaration}\n{definition}"))],
        );
        let definitions = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["label"].as_str().unwrap().contains("::Run()"))
            .map(|n| n["id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(definitions.len(), 1, "{declaration} / {definition}");
        assert!(
            !edges(&result)
                .iter()
                .any(|e| e["relation"] == "method" && definitions.contains(&e["target"])),
            "{declaration} / {definition}"
        );
    }
}

#[test]
fn primary_template_owner_preserves_qualifiers_namespace_and_guards() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[(
            "box.cpp",
            "namespace ns {
template<class T> struct Box { bool Run() const & noexcept; void Next(); };
template<class T> bool Box<T>::Run() const & noexcept {
    int values[] = {
#if FEATURE
Next(),
#else
0,
#endif
    };
    return true;
}
}
",
        )],
    );
    let nodes = by_id(&result);
    let run_node = nodes.values().find(|n| n["label"] == ".Run()").unwrap();
    assert_eq!(run_node["_cpp_qualified"], "ns::Box::Run");
    assert_eq!(
        nodes
            .values()
            .filter(|n| n["label"].as_str().unwrap().contains("Run"))
            .count(),
        1
    );
    let found = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["source"] == run_node["id"])
        .collect::<Vec<_>>();
    assert_eq!(
        found
            .iter()
            .map(|e| nodes[e["target"].as_str().unwrap()]["label"].clone())
            .collect::<Vec<_>>(),
        [".Next()"]
    );
    assert_eq!(
        found[0]["metadata"]["cpp_conditions"],
        serde_json::json!([{"group_line": 5, "branch": 0}])
    );
    assert_eq!(found[0]["source_file"], "box.cpp");
    assert_eq!(found[0]["source_location"], "L6");
}

#[test]
fn primary_template_owner_records_are_order_and_cache_stable() {
    let (_dir, root) = tmp();
    let files = [
        (
            "box.cpp",
            "template<class T> struct Box { void Run(); void Next(); };\ntemplate<class T> void Box<T>::Run() { Next(); }",
        ),
        ("other.cpp", "void Run() {}"),
    ];
    let mut paths = write(&root, &files);
    let cold = extract(&paths, &options(&root, &root)).unwrap();
    paths.reverse();
    let warm = extract(&paths, &options(&root, &root)).unwrap();
    // A cache that holds nothing yet: cold again, in the reverse order.
    let fresh = root.join("fresh-cache");
    let reverse_cold = extract(&paths, &options(&root, &fresh)).unwrap();
    let records = |result: &Value| {
        ["nodes", "edges"]
            .iter()
            .map(|key| {
                let mut all = result[*key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        let sorted: BTreeMap<String, Value> =
                            serde_json::from_value(r.clone()).unwrap();
                        serde_json::to_string(&sorted).unwrap()
                    })
                    .collect::<Vec<_>>();
                all.sort();
                all
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(records(&cold), records(&warm));
    assert_eq!(records(&cold), records(&reverse_cold));
}

#[test]
fn dependent_receiver_does_not_bind_to_a_global_template_parameter_name() {
    for (source, caller) in [
        (
            "template<class T> void Run(T& x) { x.template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T> void Run(T* x) { x->template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T> void Run(std::unique_ptr<T>& x) { x->template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T> void Run(std::shared_ptr<T>& x) { x->template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T = int> void Run(T& x) { x.template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T> void Run() { T::template Tick<int>(); }",
            "Run()",
        ),
        (
            "template<class T> struct Holder { T value; void Run() { value.template Tick<int>(); } };",
            ".Run()",
        ),
    ] {
        let result = one(&format!(
            "struct T {{ template<class U> void Tick() {{}} }};\n{source}"
        ));
        assert!(calls(&result, caller).is_empty(), "{source}");
    }
}

#[test]
fn dependent_nested_parameter_never_uses_a_same_named_concrete_type() {
    for (parameters, dependent) in [
        ("class A", "typename A::Type"),
        ("template<class> class A", "typename A<int>::Type"),
        ("template<class> class A = Default", "typename A<int>::Type"),
    ] {
        for pointer in [false, true] {
            let (shape, access) = if pointer { ("*", "->") } else { ("&", ".") };
            let result = one(&format!(
                "namespace A {{ struct Type {{ void Work(); }}; }}\ntemplate<{parameters}> void Run({dependent}{shape} x) {{ x{access}Work(); }}"
            ));
            assert!(calls(&result, "Run()").is_empty(), "{parameters} {pointer}");
            assert!(
                !result["nodes"].as_array().unwrap().iter().any(|n| {
                    n["metadata"]["unresolved_calls"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                }),
                "{parameters} {pointer}"
            );
        }
    }
}

#[test]
fn dependent_nested_field_keeps_its_unknown_type() {
    for (parameters, dependent) in [
        ("class A", "typename A::Type"),
        ("template<class> class A", "typename A<int>::Type"),
    ] {
        let result = one(&format!(
            "namespace A {{ struct Type {{ void Work(); }}; }}\ntemplate<{parameters}> struct Holder {{ {dependent} value; void Run() {{ value.Work(); }} }};"
        ));
        assert!(calls(&result, ".Run()").is_empty(), "{parameters}");
    }
}

#[test]
fn template_template_inner_parameter_does_not_shadow_a_corpus_type() {
    let result = one("
struct Inner { void Work(); };
template<template<class Inner> class A> void Run(Inner& x) { x.Work(); }
");
    assert_eq!(labels(&calls(&result, "Run()")), [".Work()"]);
}

#[test]
fn template_template_parameter_stays_a_local_binding() {
    let result = one("template<template<class> class A> struct Holder { A<int> value; };");
    assert!(
        !result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"] == "A")
    );
}

#[test]
fn dependent_local_shapes_never_use_the_in_file_member_fallback() {
    for (declaration, expression) in [
        ("typename A<int>::Type x, y;", "x.Work(); y.Work();"),
        ("t x;", "x.Work();"),
        ("Container<t> x;", "x.Work();"),
        ("std::unique_ptr<t> x;", "x->Work();"),
    ] {
        let result = one(&format!(
            "namespace A {{ struct Type {{ void Work(); }}; }}\ntemplate<template<class> class A, class t> void Run() {{ {declaration} {expression} }}"
        ));
        assert!(calls(&result, "Run()").is_empty(), "{declaration}");
    }
}

#[test]
fn dependent_binding_does_not_suppress_another_functions_auto_receiver() {
    let result = one("
struct Known { void Paint(); }; Known Make();
template<class t> void Other(t& x) { x.Paint(); }
void Run() { auto x = Make(); x.Paint(); }
");
    assert!(calls(&result, "Other()").is_empty());
    assert_eq!(labels(&calls(&result, "Run()")), [".Paint()"]);
}

#[test]
fn auto_local_shadows_an_unknown_dependent_field() {
    let result = one("
struct Known { void Paint(); }; Known Make();
template<class t> struct Holder {
    t value;
    void Run() { auto value = Make(); value.Paint(); }
};
");
    assert_eq!(labels(&calls(&result, ".Run()")), [".Paint()"]);
}

#[test]
fn qualified_concrete_template_argument_stays_known_with_a_shadowing_parameter() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "global.hpp",
                "struct T { template<class U> void Tick() {} };",
            ),
            (
                "types.hpp",
                "namespace ns { struct T { template<class U> void Tick() {} }; }",
            ),
            (
                "use.cpp",
                "#include \"global.hpp\"\n#include \"types.hpp\"\ntemplate<class T> void Run(std::unique_ptr<ns::T>& x) { x->template Tick<int>(); }",
            ),
        ],
    );
    let targets = calls(&result, "Run()");
    assert_eq!(labels(&targets), [".Tick()"]);
    let nodes = by_id(&result);
    let owners = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "method" && e["target"] == targets[0]["id"])
        .map(|e| nodes[e["source"].as_str().unwrap()]["_cpp_qualified"].clone())
        .collect::<Vec<_>>();
    assert_eq!(owners, ["ns::T"]);
}

#[test]
fn local_callable_shadows_a_free_template_function() {
    let result = one("
template<class T> void Tick() {}
void Run() { auto Tick = [] {}; Tick<int>(); }
");
    assert!(calls(&result, "Run()").is_empty());
}

#[test]
fn incremental_template_call_uses_serialized_header_context() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "worker.hpp",
                "struct Worker { template<class T> void Tick() {} };",
            ),
            (
                "use.cpp",
                "#include \"worker.hpp\"\nvoid Run(Worker& w) { w.Tick<int>(); }",
            ),
        ],
    );
    let result: Value = serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
    let caller = root.join("use.cpp");
    let text = fs::read_to_string(&caller).unwrap();
    fs::write(&caller, format!("{text}\n// edit\n")).unwrap();
    let updated = extract(
        std::slice::from_ref(&caller),
        &ExtractOptions {
            resolution_context_nodes: result["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|n| n["source_file"] != "use.cpp")
                .cloned()
                .collect(),
            resolution_context_edges: edges(&result)
                .iter()
                .filter(|e| e["source_file"] != "use.cpp")
                .cloned()
                .collect(),
            ..options(&root, &root)
        },
    )
    .unwrap();
    let mut nodes = by_id(&result);
    nodes.extend(by_id(&updated));
    let targets = edges(&updated)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| nodes[e["target"].as_str().unwrap()]["label"].clone())
        .collect::<Vec<_>>();
    assert_eq!(targets, [".Tick()"]);
    assert!(
        !updated["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["source_file"] == "worker.hpp")
    );
}
