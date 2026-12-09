// Adapted from Graphify 0.9.127 (3ede0a29, #5800, #5797), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_type_stub_ids.py
//! A sourceless type stub must keep a full build's id on an incremental run.
//! When two files reference a type no file defines, a full build salts one
//! copy per file (`a_swift_int`, `b_swift_int`); a single referencing file
//! keeps the bare `int`. Each end-to-end test compares the incremental graph
//! with a fresh full build of the same tree.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn cli(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(project: &Path, command: &str) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let links = graph.get("links").or_else(|| graph.get("edges")).unwrap();
    let edges: BTreeSet<(String, String, String)> = links
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    let mut nodes: BTreeSet<String> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    if command == "extract" {
        // A repeated extract keeps a sourceless stub nothing references any
        // more (#5726); such orphans are left out, as upstream does.
        let linked = edges
            .iter()
            .flat_map(|(s, t, _)| [s.clone(), t.clone()])
            .collect::<BTreeSet<_>>();
        for n in graph["nodes"].as_array().unwrap() {
            let id = text(&n["id"]);
            if n["source_file"].as_str().is_none_or(|s| s.is_empty()) && !linked.contains(&id) {
                nodes.remove(&id);
            }
        }
    }
    (nodes, edges)
}

/// Write `files`; a `None` text deletes the file.
fn apply(root: &Path, files: &[(&str, Option<&str>)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        match text {
            None => fs::remove_file(&path).unwrap(),
            Some(text) => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        }
    }
}

const SWIFT_A: &str = "class A { func a(x: String) -> Int { return 1 } }\n";
const SWIFT_B: &str = "class B { func b(x: String) -> Int { return 2 } }\n";
const SWIFT_C: &str = "class C { func c(x: String) -> Int { return 3 } }\n";
const SCALA_A: &str = "class A { def a(x: String): Int = 1 }\n";
const SCALA_B: &str = "class B { def b(x: String): Int = 2 }\n";

type Change = Vec<(&'static str, Option<String>)>;
/// (name, initial tree, change: an edit, an addition or a deletion).
type Case = (&'static str, Vec<(&'static str, &'static str)>, Change);

fn cases() -> Vec<Case> {
    let edited = |s: &str| Some(format!("{s}// edited\n"));
    vec![
        (
            "swift-edit-one-of-two",
            vec![("A.swift", SWIFT_A), ("B.swift", SWIFT_B)],
            vec![("A.swift", edited(SWIFT_A))],
        ),
        (
            "scala-edit-one-of-two",
            vec![("A.scala", SCALA_A), ("B.scala", SCALA_B)],
            vec![("A.scala", edited(SCALA_A))],
        ),
        (
            "swift-delete-one-of-two",
            vec![("A.swift", SWIFT_A), ("B.swift", SWIFT_B)],
            vec![("B.swift", None)],
        ),
        (
            "swift-edit-drops-the-reference",
            vec![("A.swift", SWIFT_A), ("B.swift", SWIFT_B)],
            vec![("A.swift", Some("class A { func a() { } }\n".into()))],
        ),
        (
            "swift-edit-drops-the-reference-two-remain",
            vec![
                ("A.swift", SWIFT_A),
                ("B.swift", SWIFT_B),
                ("C.swift", SWIFT_C),
            ],
            vec![("A.swift", Some("class A { func a() { } }\n".into()))],
        ),
        (
            "swift-delete-one-of-three",
            vec![
                ("A.swift", SWIFT_A),
                ("B.swift", SWIFT_B),
                ("C.swift", SWIFT_C),
            ],
            vec![("C.swift", None)],
        ),
        (
            "swift-add-a-third-holder",
            vec![("A.swift", SWIFT_A), ("B.swift", SWIFT_B)],
            vec![("C.swift", Some(SWIFT_C.into()))],
        ),
        (
            "swift-partner-keeps-its-other-stubs",
            vec![
                ("A.swift", "class A { func a() -> Int { return 1 } }\n"),
                ("B.swift", SWIFT_B),
                ("C.swift", "class C { func c(x: String) { } }\n"),
            ],
            vec![("A.swift", None)],
        ),
        (
            "swift-type-name-that-looks-salted",
            vec![
                (
                    "A.swift",
                    "class A { func a() -> A_Swift_Int { fatalError() } }\n",
                ),
                ("B.swift", "class B { func b() -> Int { return 2 } }\n"),
            ],
            vec![(
                "B.swift",
                Some("class B { func b() -> Int { return 2 } }\n// edited\n".into()),
            )],
        ),
        (
            "rust-edit-one-of-two",
            vec![
                ("src/a.rs", "pub fn a(x: Foo) -> Bar { todo!() }\n"),
                ("src/b.rs", "pub fn b(x: Foo) -> Bar { todo!() }\n"),
            ],
            vec![(
                "src/a.rs",
                Some("pub fn a(x: Foo) -> Bar { todo!() }\n// edited\n".into()),
            )],
        ),
        (
            "go-delete-one-of-two",
            vec![
                ("go.mod", "module ex\n\ngo 1.21\n"),
                (
                    "a.go",
                    "package main\n\nfunc a(x Foo) Bar { return Bar{} }\n",
                ),
                (
                    "b.go",
                    "package main\n\nfunc b(x Foo) Bar { return Bar{} }\n",
                ),
            ],
            vec![("b.go", None)],
        ),
    ]
}

#[test]
fn type_stub_ids_match_a_full_build() {
    for command in ["extract", "update"] {
        for (case, before, change) in cases() {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let before_files = before
                .iter()
                .map(|(r, t)| (*r, Some(*t)))
                .collect::<Vec<_>>();
            let change_files = change
                .iter()
                .map(|(r, t)| (*r, t.as_deref()))
                .collect::<Vec<_>>();
            let incremental = base.join("incremental");
            apply(&incremental, &before_files);
            cli(&incremental, command);
            apply(&incremental, &change_files);
            cli(&incremental, command);

            let mut merged: BTreeMap<&str, Option<&str>> = BTreeMap::new();
            for (rel, text) in before_files.iter().chain(change_files.iter()) {
                merged.insert(*rel, *text);
            }
            let full_files = merged
                .into_iter()
                .filter(|(_, t)| t.is_some())
                .collect::<Vec<_>>();
            let full = base.join("full");
            apply(&full, &full_files);
            cli(&full, command);

            let (inc_nodes, inc_edges) = shape(&incremental, command);
            let (full_nodes, full_edges) = shape(&full, command);
            assert_eq!(
                inc_edges,
                full_edges,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_edges.difference(&full_edges).collect::<Vec<_>>(),
                full_edges.difference(&inc_edges).collect::<Vec<_>>()
            );
            assert_eq!(
                inc_nodes,
                full_nodes,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
                full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
            );
        }
    }
}

fn identity(root: &Path) -> impl Fn(&str) -> Option<String> + '_ {
    move |source: &str| {
        if source.is_empty() {
            return None;
        }
        let path = Path::new(source);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        Some(path.to_string_lossy().replace('\\', "/"))
    }
}

/// A stored graph where each of `files` holds a salted `Int` stub.
fn stored(files: &[&str]) -> (Vec<Value>, Vec<Value>) {
    let mut nodes = vec![];
    let mut edges = vec![];
    for rel in files {
        let id = graphicle::ids::make_id([*rel]);
        // Not path-prefixed: only the stub is salted.
        let owner = format!("fn_of_{id}");
        let stub = format!("{id}_int");
        nodes.push(json!({"id": owner, "label": ".fn()", "source_file": rel}));
        nodes.push(json!({"id": stub, "label": "Int", "source_file": ""}));
        edges.push(
            json!({"source": owner, "target": stub, "relation": "references",
                          "source_file": rel}),
        );
    }
    (nodes, edges)
}

#[test]
fn salted_stub_holders_reads_the_owner_from_the_stubs_edges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut nodes, mut edges) = stored(&["A.swift", "sub/B.swift"]);
    // A bare stub two files reference, a sourceless node whose id looks
    // prefixed but is referenced from another file, and a bare stub of a
    // type whose own name starts like its file's path: none is salted.
    nodes.extend([
        json!({"id": "string", "label": "String", "source_file": ""}),
        json!({"id": "a_swift_other", "label": "Other", "source_file": ""}),
        json!({"id": "a_swift_widget", "label": "A_Swift_Widget", "source_file": ""}),
    ]);
    edges.extend([
        json!({"source": "fn_of_a_swift", "target": "string", "relation": "references",
               "source_file": "A.swift"}),
        json!({"source": "fn_of_sub_b_swift", "target": "string", "relation": "references",
               "source_file": "sub/B.swift"}),
        json!({"source": "fn_of_sub_b_swift", "target": "a_swift_other",
               "relation": "references", "source_file": "sub/B.swift"}),
        json!({"source": "fn_of_a_swift", "target": "a_swift_widget", "relation": "references",
               "source_file": "A.swift"}),
    ]);
    let holders = graphicle::watch::salted_stub_holders(&nodes, &edges, &identity(&root), &root);
    let posix = |rel: &str| root.join(rel).to_string_lossy().replace('\\', "/");
    let want = BTreeMap::from([(
        "int".to_string(),
        BTreeSet::from([posix("A.swift"), posix("sub/B.swift")]),
    )]);
    assert_eq!(holders, want);
}

#[test]
fn collision_partners_join_only_the_last_other_stub_holder() {
    type PartnerCase = (
        &'static [&'static str],
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: [PartnerCase; 4] = [
        // Last other holder.
        (&["A.swift", "B.swift"], "A.swift", &[], &["B.swift"]),
        // Two others remain.
        (&["A.swift", "B.swift", "C.swift"], "A.swift", &[], &[]),
        // Deleted holder.
        (
            &["A.swift", "B.swift"],
            "D.swift",
            &["B.swift"],
            &["A.swift"],
        ),
        // The target holds no stub.
        (&["A.swift", "B.swift"], "D.swift", &[], &[]),
    ];
    for (holders, target, deleted, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut live = holders
            .iter()
            .chain([&target])
            .filter(|r| !deleted.contains(*r))
            .copied()
            .collect::<Vec<_>>();
        live.sort();
        live.dedup();
        for rel in &live {
            fs::write(root.join(rel), "").unwrap();
        }
        let (nodes, edges) = stored(holders);
        let deleted_ids = deleted
            .iter()
            .map(|rel| root.join(rel).to_string_lossy().replace('\\', "/"))
            .collect::<BTreeSet<_>>();
        let code = live
            .iter()
            .map(|rel| root.join(rel))
            .collect::<Vec<PathBuf>>();
        let partners = graphicle::watch::id_collision_partners(
            &[root.join(target)],
            &deleted_ids,
            &code,
            &nodes,
            &identity(&root),
            &root,
            &|_| false,
            &edges,
        );
        let got = partners
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>();
        assert_eq!(got, expected.to_vec(), "{holders:?} {target} {deleted:?}");
    }
}

#[test]
fn context_stub_id_salts_a_lone_batch_stub_but_not_a_real_definition() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let a = root.join("A.swift").to_string_lossy().into_owned();
    let mut nodes = vec![
        json!({"id": "a_fn", "label": ".fn()", "source_file": a}),
        json!({"id": "int", "label": "Int", "source_file": "", "origin_file": a}),
        json!({"id": "string", "label": "String", "source_file": "", "origin_file": a}),
        json!({"id": "real", "label": "Real", "source_file": a}),
    ];
    let mut edges = vec![
        json!({"source": "a_fn", "target": "int", "relation": "references", "source_file": a}),
        json!({"source": "a_fn", "target": "string", "relation": "references", "source_file": a}),
        json!({"source": "a_fn", "target": "real", "relation": "references", "source_file": a}),
    ];
    let mut raw: Vec<Value> = vec![];
    graphicle::extractors::resolution::disambiguate_colliding_node_ids(
        &mut nodes,
        &mut edges,
        &mut raw[..],
        &root,
        &[],
        &["int".to_string(), "real".to_string()],
    );
    // `int` is held salted outside the batch; `string` is not; `real` is a
    // source-backed definition, never a stub.
    let ids = nodes
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["a_fn", "a_swift_int", "string", "real"]);
    let targets = edges
        .iter()
        .map(|e| e["target"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(targets, ["a_swift_int", "string", "real"]);
}
