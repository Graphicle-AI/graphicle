// Adapted from Graphify 0.9.130 (c1436f1d, #5966), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_undirected_mutual_call.py
//! A mutual call keeps both directions visible in the undirected build: the
//! dropped reverse-direction leg is kept as a `reverse_call` stamp (with its
//! call sites) on the surviving edge, and callers, callees, chain and the
//! command line's `path` read it back. An incremental rebuild of the kept
//! edge's file carries the whole stamp onto the fresh edge.
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, build_from_json};
use graphicle::graph::Graph;
use graphicle::terse::{self, Hit, TerseGraph};
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const WALK: &str = "def visit(node):\n    for child in node.children:\n        expand(child)\n\n\ndef expand(node):\n    visit(node)\n";

fn extraction(root: &Path, files: &[(&str, &str)]) -> Value {
    let mut paths = vec![];
    for (name, body) in files {
        let p = root.join(name);
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    let cache = tempfile::tempdir().unwrap();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn build(root: &Path, r: &Value) -> Graph {
    let mut x = json!({"nodes": r["nodes"], "edges": r["edges"], "hyperedges": []});
    build_from_json(&mut x, false, Some(root), &mut Diagnostics::default()).unwrap()
}

fn calls(g: &Graph) -> Vec<Value> {
    g.iter_edges()
        .filter(|(_, _, e)| e.attributes.get("relation").and_then(Value::as_str) == Some("calls"))
        .map(|(_, _, e)| {
            json!({
                "reverse_call": e.attributes.get("reverse_call").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

fn tmp() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn mutual(root: &Path) -> Graph {
    let r = extraction(root, &[("walk.py", WALK)]);
    build(root, &r)
}

fn terse_of(g: &Graph, root: &Path) -> TerseGraph {
    TerseGraph::new(&g.to_node_link("links"), root)
}

#[test]
fn mutual_call_stamps_the_kept_edge() {
    let (_d, root) = tmp();
    let c = calls(&mutual(&root));
    assert_eq!(c.len(), 1, "one stored edge per pair: {c:?}");
    let stamp = &c[0]["reverse_call"];
    assert!(stamp.is_object(), "{stamp}");
    assert_eq!(stamp["source_file"], "walk.py");
    assert!(!stamp["source_location"].is_null());
}

#[test]
fn one_way_call_is_not_stamped() {
    let (_d, root) = tmp();
    let r = extraction(
        &root,
        &[("a.py", "def a():\n    b()\n\n\ndef b():\n    return 1\n")],
    );
    let c = calls(&build(&root, &r));
    assert_eq!(c.len(), 1);
    assert!(c.iter().all(|e| e["reverse_call"].is_null()));
}

#[test]
fn callees_see_the_dropped_leg() {
    let (_d, root) = tmp();
    let graph = terse_of(&mutual(&root), &root);
    let r = terse::cmd_callees(&graph, "visit");
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("expand()"), "{}", r.out);
}

#[test]
fn callers_see_the_dropped_leg() {
    let (_d, root) = tmp();
    let graph = terse_of(&mutual(&root), &root);
    let none = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { None };
    let r = terse::cmd_callers_with(&graph, "expand", 1, &none);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("visit()"), "{}", r.out);
}

#[test]
fn chain_uses_the_dropped_leg() {
    let (_d, root) = tmp();
    let graph = terse_of(&mutual(&root), &root);
    let r = terse::cmd_chain(&graph, "visit", "expand");
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(!r.out.contains("no call path"), "{}", r.out);
    assert!(
        r.out.contains("visit()") && r.out.contains("expand()"),
        "{}",
        r.out
    );
}

#[test]
fn chain_renders_each_hop_in_the_traversed_direction() {
    let (_d, root) = tmp();
    let graph = terse_of(&mutual(&root), &root);
    let r = terse::cmd_chain(&graph, "visit", "expand");
    assert_eq!(r.code, terse::EXIT_OK);
    // The hop visit -> expand is the dropped leg: its own call site.
    assert!(r.out.contains("visit() -> expand()"), "{}", r.out);
    assert!(r.out.contains("walk.py:3"), "{}", r.out);
    assert!(r.out.contains("expand(child)"), "{}", r.out);
    let r = terse::cmd_chain(&graph, "expand", "visit");
    assert_eq!(r.code, terse::EXIT_OK);
    // The kept leg keeps its own site.
    assert!(r.out.contains("expand() -> visit()"), "{}", r.out);
    assert!(r.out.contains("walk.py:7"), "{}", r.out);
    assert!(r.out.contains("visit(node)"), "{}", r.out);
}

const XFILE_A: &str = "from b import expand\n\n\ndef visit(node):\n    expand(node)\n";
const XFILE_B: &str = "from a import visit\n\n\ndef expand(node):\n    visit(node)\n";

fn incremental_call_edges(root: &Path, changed: Option<Vec<std::path::PathBuf>>) -> Vec<Value> {
    let options = RebuildOptions {
        changed_paths: changed,
        acquire_lock: false,
        force: true,
        ..Default::default()
    };
    let result = watch::rebuild(root, &options).unwrap();
    assert!(result.success, "{:?}", result.messages);
    let data: Value = serde_json::from_str(
        &fs::read_to_string(
            root.join(graphicle::paths::OUT_DIR.as_str())
                .join("graph.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let mut x = json!({"nodes": data["nodes"], "edges": data["links"], "hyperedges": []});
    let g = build_from_json(
        &mut x,
        data["directed"].as_bool().unwrap_or(false),
        None,
        &mut Diagnostics::default(),
    )
    .unwrap();
    calls(&g)
}

/// Re-extracting only the kept edge's file moves the whole stamp (file and
/// line) onto the fresh edge.
#[test]
fn incremental_rebuild_carries_the_dropped_legs_call_site() {
    let (_d, root) = tmp();
    fs::write(root.join("a.py"), XFILE_A).unwrap();
    fs::write(root.join("b.py"), XFILE_B).unwrap();
    let edges = incremental_call_edges(&root, None);
    assert_eq!(edges.len(), 1, "{edges:?}");
    let stamp = &edges[0]["reverse_call"];
    assert!(stamp.is_object(), "{stamp}");
    assert_eq!(stamp["source_file"], "b.py");
    assert!(!stamp["source_location"].is_null());
    fs::write(root.join("a.py"), format!("# edited\n{XFILE_A}")).unwrap();
    let edges = incremental_call_edges(&root, Some(vec![root.join("a.py")]));
    assert_eq!(edges.len(), 1, "{edges:?}");
    let stamp = &edges[0]["reverse_call"];
    assert!(stamp.is_object(), "the stamp keeps the call site: {stamp}");
    assert_eq!(stamp["source_file"], "b.py");
    assert!(!stamp["source_location"].is_null());
}

/// A mutual pair called from several places keeps every dropped-direction
/// call site.
#[test]
fn multiple_dropped_call_sites_accumulate() {
    let (_d, root) = tmp();
    let mut r = extraction(&root, &[("walk.py", WALK)]);
    let dropped = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["relation"] == "calls" && e["source"].as_str().is_some_and(|s| s.ends_with("visit"))
        })
        .cloned()
        .unwrap();
    let mut extra = dropped.clone();
    extra["source_location"] = json!("L4");
    r["edges"].as_array_mut().unwrap().push(extra);
    let g = build(&root, &r);
    let c = calls(&g);
    assert_eq!(c.len(), 1);
    let stamp = &c[0]["reverse_call"];
    let mut sites = vec![stamp["source_location"].as_str().unwrap_or("").to_string()];
    for s in stamp["also_seen"].as_array().into_iter().flatten() {
        sites.push(s["source_location"].as_str().unwrap_or("").to_string());
    }
    sites.sort();
    assert_eq!(sites, vec!["L3", "L4"]);
    let graph = terse_of(&g, &root);
    let r = terse::cmd_callees(&graph, "visit");
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(
        r.out.contains("walk.py:3") && r.out.contains("walk.py:4"),
        "{}",
        r.out
    );
}

/// A `path` hop along the dropped mutual-call leg is a real call in the
/// traversed direction, so the arrow points forward.
#[test]
fn path_renders_a_reverse_call_hop_forward() {
    let (_d, root) = tmp();
    let g = mutual(&root);
    let graph_path = root.join("graph.json");
    fs::write(&graph_path, g.to_node_link("links").to_string()).unwrap();
    let run = |src: &str, tgt: &str| {
        let argv: Vec<String> = ["path", src, tgt, "--graph", graph_path.to_str().unwrap()]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let out = graphicle::cli::run(&argv);
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        out.stdout
    };
    let out = run("visit", "expand");
    assert!(
        out.contains("visit() --calls [EXTRACTED]--> expand()"),
        "{out}"
    );
    assert!(!out.contains("<--calls"), "{out}");
    let out = run("expand", "visit");
    assert!(
        out.contains("expand() --calls [EXTRACTED]--> visit()"),
        "{out}"
    );
    assert!(!out.contains("<--calls"), "{out}");
}
