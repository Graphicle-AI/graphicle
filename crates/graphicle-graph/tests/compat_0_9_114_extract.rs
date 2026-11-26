// Adapted from Graphify 0.9.114, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_ast_semantic_tie.py, tests/test_build.py,
// tests/test_serve.py, tests/test_java_lombok_getters.py
//! Build, serve and extraction changes ported from Graphify 0.9.114: an
//! AST edge wins a tie with its semantic copy (#5334), only a member's
//! usage edge loses to its membership edge (#2391), a `call` filter keeps
//! cross-repo calls, and Lombok `@Getter` getters (#5148).
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::path::PathBuf;

fn build(extraction: Value) -> graphicle::graph::Graph {
    let mut d = graphicle::build::Diagnostics::default();
    graphicle::build::build_from_json(&mut extraction.clone(), false, None, &mut d).unwrap()
}

fn edge(g: &graphicle::graph::Graph, a: &str, b: &str) -> Value {
    let edges = g.edges_between(&json!(a), &json!(b));
    assert_eq!(edges.len(), 1, "{a} {b}");
    serde_json::to_value(&edges[0].attributes).unwrap()
}

fn nodes() -> Value {
    json!([
        {"id": "service_place", "label": ".place()", "file_type": "code", "source_file": "src/service.py", "source_location": "L5", "_origin": "ast"},
        {"id": "helpers_normalize", "label": "normalize()", "file_type": "code", "source_file": "src/helpers.py", "source_location": "L1", "_origin": "ast"},
    ])
}

#[test]
fn ast_edge_wins_a_tie_with_its_semantic_copy() {
    let ast = json!({"source": "service_place", "target": "helpers_normalize", "relation": "calls", "confidence": "EXTRACTED", "source_file": "src/service.py", "source_location": "L6", "_origin": "ast"});
    let copy = json!({"source": "service_place", "target": "helpers_normalize", "relation": "calls", "confidence": "EXTRACTED", "confidence_score": 1.0, "source_file": "docs/notes.md", "source_location": "L3", "_origin": "semantic"});
    for edges in [
        vec![ast.clone(), copy.clone()],
        vec![copy.clone(), ast.clone()],
    ] {
        let g = build(json!({"nodes": nodes(), "edges": edges, "hyperedges": []}));
        let kept = edge(&g, "service_place", "helpers_normalize");
        assert_eq!(kept["_origin"], "ast", "{kept}");
        assert_eq!(kept["source_file"], "src/service.py");
        assert_eq!(kept["source_location"], "L6");
    }
    // Arriving second, the AST edge wins despite a lower score.
    let mut scored = ast.clone();
    scored["confidence_score"] = json!(0.85);
    let g = build(json!({"nodes": nodes(), "edges": [copy, scored], "hyperedges": []}));
    assert_eq!(
        edge(&g, "service_place", "helpers_normalize")["_origin"],
        "ast"
    );
}

fn member_pair(structural: &str, back: &str, owner_first: bool) -> Value {
    let (src, tgt) = if owner_first { ("a", "b") } else { ("b", "a") };
    let g = build(json!({
        "nodes": [
            {"id": "a", "label": "A", "file_type": "code", "source_file": "a.py"},
            {"id": "b", "label": "B", "file_type": "code", "source_file": "a.py"},
        ],
        "edges": [
            {"source": src, "target": tgt, "relation": structural, "confidence": "EXTRACTED", "source_file": "a.py", "source_location": "L4"},
            {"source": tgt, "target": src, "relation": back, "confidence": "EXTRACTED", "source_file": "a.py", "source_location": "L5"},
        ],
    }));
    edge(&g, "a", "b")
}

#[test]
fn membership_beats_only_an_opposite_usage_edge() {
    for structural in ["method", "contains"] {
        for owner_first in [true, false] {
            for usage in [
                "calls",
                "indirect_call",
                "instantiates",
                "uses_static_prop",
                "references_constant",
            ] {
                let kept = member_pair(structural, usage, owner_first);
                assert_eq!(kept["relation"], structural, "{usage}");
            }
        }
    }
    // Only usage edges lose to membership: an opposite non-usage relation
    // keeps the last write, as upstream tests it (`contains` stored first).
    for other in ["inherits", "implements", "imports_from", "custom_rel"] {
        let kept = member_pair("contains", other, true);
        assert_eq!(kept["relation"], other, "{other}");
    }
}

#[test]
fn call_filter_keeps_cross_repo_calls() {
    let data = json!({"directed": false, "multigraph": false, "graph": {},
    "nodes": [{"id": "a", "label": "a()"}, {"id": "b", "label": "b()"}, {"id": "c", "label": "C"}],
    "links": [
        {"source": "a", "target": "b", "relation": "calls", "context": "cross_repo"},
        {"source": "a", "target": "c", "relation": "references", "context": "cross_repo"},
    ]});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let h = graphicle::serve_text::filter_contexts(&g, &["call".to_string()]).unwrap();
    let relations = h
        .iter_edges()
        .map(|(_, _, e)| e.attributes.get("relation").cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    assert_eq!(relations, vec![json!("calls")]);
}

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn lombok_getter_types_a_chain() {
    let r = run(&[
        (
            "Model.java",
            "import lombok.Getter;\npublic class Model {\n  @Getter private static Model instance = new Model();\n  @Getter(AccessLevel.NONE) private Worker hidden;\n  public void work() {}\n}\n",
        ),
        (
            "Use.java",
            "class Use {\n  void go() { Model.getInstance().work(); }\n}\n",
        ),
    ]);
    let nodes = r["nodes"].as_array().unwrap();
    let id = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .map(|n| n["id"].as_str().unwrap().to_string())
    };
    let getter = id(".getInstance()").expect("getter node");
    assert!(id(".getHidden()").is_none());
    let getter_node = nodes.iter().find(|n| n["id"] == getter.as_str()).unwrap();
    assert_eq!(getter_node["metadata"]["lombok"], "Getter");
    let calls = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (e["source"].as_str().unwrap(), e["target"].as_str().unwrap()))
        .collect::<Vec<_>>();
    let go = id(".go()").unwrap();
    assert!(calls.contains(&(go.as_str(), getter.as_str())), "{calls:?}");
    assert!(
        calls.contains(&(go.as_str(), id(".work()").unwrap().as_str())),
        "{calls:?}"
    );
}

// --- Kotlin member calls through the receiver's declared type -----------
// test_kotlin_interface_dispatch.py (8e90449c)

/// `((source label, file, line), (target label, file, line))` of each
/// `relation` edge.
type At = (String, String, String);
fn located(r: &Value, relation: &str) -> Vec<(At, At)> {
    let nodes = r["nodes"].as_array().unwrap();
    let at = |id: &Value| {
        nodes.iter().find(|n| n["id"] == *id).map(|n| {
            let file = std::path::Path::new(n["source_file"].as_str().unwrap_or(""))
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                n["label"].as_str().unwrap_or("").to_string(),
                file,
                n["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
    };
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .filter_map(|e| Some((at(&e["source"])?, at(&e["target"])?)))
        .collect()
}

const GREETERS: &str = "interface Greeter {\n    fun greet()\n}\nclass Hello : Greeter {\n    override fun greet() {}\n}\nclass Hi : Greeter {\n    override fun greet() {}\n}\n";

#[test]
fn kotlin_call_through_an_interface_typed_receiver_lands_on_the_interface() {
    for usage in [
        "class Use {\n    fun use(g: Greeter) {\n        g.greet()\n    }\n}\n",
        "class Use(private val g: Greeter) {\n    fun use() {\n        g.greet()\n    }\n}\n",
        "class Use {\n    fun use() {\n        val g: Greeter = Hello()\n        g.greet()\n    }\n}\n",
    ] {
        let r = run(&[("a.kt", &format!("{GREETERS}{usage}"))]);
        let calls = located(&r, "calls")
            .into_iter()
            .filter(|(_, t)| t.0 == ".greet()")
            .map(|(s, t)| (s.0, t.2))
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            vec![(".use()".to_string(), "L2".to_string())],
            "{usage}"
        );
        let mut dispatch = located(&r, "dispatches_to")
            .into_iter()
            .filter(|(s, _)| s.2 == "L2")
            .map(|(_, t)| t.2)
            .collect::<Vec<_>>();
        dispatch.sort();
        assert_eq!(dispatch, ["L5", "L8"], "{usage}");
    }
}

#[test]
fn kotlin_receiver_typed_in_another_file_resolves_across_files() {
    let r = run(&[
        ("Greeter.kt", "interface Greeter {\n    fun greet()\n}\n"),
        (
            "Hello.kt",
            "class Hello : Greeter {\n    override fun greet() {}\n}\n",
        ),
        (
            "Hi.kt",
            "class Hi : Greeter {\n    override fun greet() {}\n}\n",
        ),
        (
            "Use.kt",
            "class Use {\n    fun use(g: Greeter) {\n        g.greet()\n    }\n}\n",
        ),
    ]);
    let files = located(&r, "calls")
        .into_iter()
        .filter(|(s, _)| s.0 == ".use()")
        .map(|(_, t)| t.1)
        .collect::<Vec<_>>();
    assert_eq!(files, ["Greeter.kt"]);
}

#[test]
fn kotlin_local_and_untyped_receivers() {
    // A local constructed value types its receiver; a shadowing local hides
    // the property's type.
    for usage in [
        "class Use {\n    fun use() {\n        val g = Hi()\n        g.greet()\n    }\n}\n",
        "class Use(private val g: Greeter) {\n    fun use() {\n        val g = Hi()\n        g.greet()\n    }\n}\n",
    ] {
        let r = run(&[("a.kt", &format!("{GREETERS}{usage}"))]);
        let lines = located(&r, "calls")
            .into_iter()
            .filter(|(s, t)| s.0 == ".use()" && t.0 == ".greet()")
            .map(|(_, t)| t.2)
            .collect::<Vec<_>>();
        assert_eq!(lines, ["L8"], "{usage}");
    }
    // An untyped receiver does not guess between same-named methods.
    let r = run(&[(
        "a.kt",
        &format!(
            "{GREETERS}class Use {{\n    fun use(xs: List<Greeter>) {{\n        xs.forEach {{ it.greet() }}\n    }}\n}}\n"
        ),
    )]);
    assert!(!located(&r, "calls").iter().any(|(_, t)| t.0 == ".greet()"));
    // ... but binds a name declared once.
    let r = run(&[(
        "a.kt",
        "class Box {\n    fun unpack() {}\n}\nfun use(make: () -> Box) {\n    val b = make()\n    b.unpack()\n}\n",
    )]);
    assert!(
        located(&r, "calls")
            .iter()
            .any(|(s, t)| s.0 == "use()" && t.0 == ".unpack()" && t.2 == "L2")
    );
}

// --- `sys.path.insert` plain imports bind member calls (#5253) ----------

#[test]
fn plain_import_member_call_binds_to_function_node() {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("skills/s/scripts")).unwrap();
    let b = root.join("bin/b.py");
    std::fs::write(&b, "def f():\n    return 1\n").unwrap();
    let c = root.join("skills/s/scripts/c.py");
    std::fs::write(
        &c,
        "import sys\nsys.path.insert(0, '../../bin')\nimport b\n\ndef other():\n    return b.f()\n",
    )
    .unwrap();
    let r = extract(
        &[b, c],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let nodes = r["nodes"].as_array().unwrap();
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let from_c = |relations: &[&str]| {
        r["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| relations.contains(&e["relation"].as_str().unwrap_or("")))
            .filter(|e| {
                e["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with("c.py"))
            })
            .filter(|e| e["target"] != "sys")
            .cloned()
            .collect::<Vec<_>>()
    };
    let calls = from_c(&["calls"]);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(label(&calls[0]["target"]), "f()");
    let imports = from_c(&["imports", "imports_from"]);
    assert_eq!(imports.len(), 1, "{imports:?}");
    assert_eq!(label(&imports[0]["target"]), "b.py");
}

// --- VB.NET multi-line strings (#5320) ----------------------------------

#[test]
fn vbnet_methods_after_a_multiline_string_survive() {
    let body = "Public Class Demo\n    Public Sub Antes()\n        Dim a = 1\n    End Sub\n    Public Sub Medio(ByVal id As String)\n        Dim s = \"\n        var el = document.getElementById('abc');\n        return el;\"\n        Antes()\n    End Sub\n\n    Public Sub Despues()\n        Antes()\n    End Sub\nEnd Class\n";
    let r = run(&[("Demo.vb", body)]);
    let nodes = r["nodes"].as_array().unwrap();
    let node = |label: &str| nodes.iter().find(|n| n["label"] == label).cloned();
    for label in ["Antes()", "Medio()", "Despues()"] {
        assert!(node(label).is_some(), "{label}: {nodes:?}");
    }
    assert_eq!(node("Despues()").unwrap()["source_location"], "L12");
    let antes = node("Antes()").unwrap()["id"].clone();
    let callers = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && e["target"] == antes)
        .map(|e| e["source"].clone())
        .collect::<Vec<_>>();
    for caller in ["Medio()", "Despues()"] {
        assert!(callers.contains(&node(caller).unwrap()["id"]), "{caller}");
    }
}
