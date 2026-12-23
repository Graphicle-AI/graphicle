// Adapted from Graphify 0.9.132 (8402c754, #6123), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_go_same_package_refs.py
//! Go same-package references must match a full build on an incremental
//! run. A Go file names its own package's types with no import and a type's
//! id is scoped to the package, so when a changed file declares or drops a
//! type, the unchanged same-directory files that reference it are
//! re-extracted too.
use serde_json::{Value, json};
use std::collections::BTreeSet;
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

const GO_MOD: &str = "module ex\n\ngo 1.21\n";
const BASE: &str = "package ex\n\ntype Base struct{}\n\nfunc (Base) Hello() int { return 1 }\n";
const EMBED: &str = "package ex\n\ntype Child struct {\n\tBase\n}\n";
const FIELD: &str = "package ex\n\ntype Holder struct {\n\tb Base\n}\n";
const PARAM: &str = "package ex\n\nfunc use(x Base) int { return 1 }\n";
const OTHER: &str = "package ex\n\nfunc f() {}\n";

type Files = Vec<(String, Option<String>)>;

fn s(files: &[(&str, Option<&str>)]) -> Files {
    files
        .iter()
        .map(|(r, t)| (r.to_string(), t.map(str::to_string)))
        .collect()
}

fn cases() -> Vec<(&'static str, Files, Files)> {
    let other_base = format!("{OTHER}\ntype Base struct{{}}\n");
    let moved = format!("{OTHER}\n{}", BASE.splitn(3, '\n').nth(2).unwrap());
    vec![
        (
            "add-declaring-file-embed",
            s(&[("go.mod", Some(GO_MOD)), ("b.go", Some(EMBED))]),
            s(&[("a.go", Some(BASE))]),
        ),
        (
            "add-declaring-file-field",
            s(&[("go.mod", Some(GO_MOD)), ("b.go", Some(FIELD))]),
            s(&[("a.go", Some(BASE))]),
        ),
        (
            "add-declaring-file-param",
            s(&[("go.mod", Some(GO_MOD)), ("b.go", Some(PARAM))]),
            s(&[("a.go", Some(BASE))]),
        ),
        (
            "add-declaring-file-type-group",
            s(&[("go.mod", Some(GO_MOD)), ("b.go", Some(EMBED))]),
            s(&[(
                "a.go",
                Some("package ex\n\ntype (\n\tBase struct{}\n\tOther int\n)\n"),
            )]),
        ),
        (
            "add-in-subpackage",
            s(&[
                ("go.mod", Some(GO_MOD)),
                (
                    "p/b.go",
                    Some(EMBED.replace("package ex", "package p").as_str()),
                ),
            ]),
            s(&[("p/a.go", Some("package p\n\ntype Base struct{}\n"))]),
        ),
        (
            "edit-declares-type",
            s(&[
                ("go.mod", Some(GO_MOD)),
                ("a.go", Some(OTHER)),
                ("b.go", Some(EMBED)),
            ]),
            s(&[("a.go", Some(other_base.as_str()))]),
        ),
        (
            "delete-declaring-file",
            s(&[
                ("go.mod", Some(GO_MOD)),
                ("a.go", Some(BASE)),
                ("b.go", Some(EMBED)),
            ]),
            s(&[("a.go", None)]),
        ),
        (
            "edit-drops-type",
            s(&[
                ("go.mod", Some(GO_MOD)),
                ("a.go", Some(other_base.as_str())),
                ("b.go", Some(FIELD)),
            ]),
            s(&[("a.go", Some(OTHER))]),
        ),
        (
            "edit-drops-type-keeps-commented-copy",
            s(&[
                ("go.mod", Some(GO_MOD)),
                ("a.go", Some(other_base.as_str())),
                ("b.go", Some(EMBED)),
            ]),
            s(&[(
                "a.go",
                Some(format!("{OTHER}\n/*\ntype Base struct{{}}\n*/\n").as_str()),
            )]),
        ),
        (
            "add-unicode-type",
            s(&[
                ("go.mod", Some(GO_MOD)),
                (
                    "b.go",
                    Some("package ex\n\ntype Child struct {\n\t\u{c4}rger\n}\n"),
                ),
            ]),
            s(&[("a.go", Some("package ex\n\ntype \u{c4}rger struct{}\n"))]),
        ),
        (
            "move-type-between-files",
            s(&[
                ("go.mod", Some(GO_MOD)),
                ("a.go", Some(BASE)),
                ("c.go", Some(OTHER)),
                ("b.go", Some(EMBED)),
            ]),
            s(&[("a.go", None), ("c.go", Some(moved.as_str()))]),
        ),
    ]
}

fn borrow(files: &Files) -> Vec<(&str, Option<&str>)> {
    files
        .iter()
        .map(|(r, t)| (r.as_str(), t.as_deref()))
        .collect()
}

#[test]
fn go_same_package_refs_match_a_full_build() {
    for command in ["extract", "update"] {
        for (case, before, change) in cases() {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            // Go ids fold in the package directory name, so both trees use one.
            let incremental = base.join("incremental/ex");
            apply(&incremental, &borrow(&before));
            cli(&incremental, command);
            apply(&incremental, &borrow(&change));
            cli(&incremental, command);
            let mut merged: Vec<(String, Option<String>)> = vec![];
            for (rel, text) in before.iter().chain(change.iter()) {
                merged.retain(|(r, _)| r != rel);
                merged.push((rel.clone(), text.clone()));
            }
            merged.retain(|(_, t)| t.is_some());
            let full = base.join("full/ex");
            apply(&full, &borrow(&merged));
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
            assert_eq!(inc_nodes, full_nodes, "{command} {case}");
        }
    }
}

fn stored() -> (Vec<Value>, Vec<Value>) {
    (
        vec![
            json!({"id": "proj_base", "label": "Base", "source_file": "a.go"}),
            json!({"id": "proj_child", "label": "Child", "source_file": "b.go"}),
            json!({"id": "fmt", "label": "fmt", "source_file": ""}),
        ],
        vec![
            json!({"source": "proj_child", "target": "proj_base", "relation": "embeds",
                   "confidence": "EXTRACTED", "source_file": "b.go", "_origin": "ast"}),
            json!({"source": "proj_child", "target": "fmt", "relation": "references",
                   "confidence": "EXTRACTED", "source_file": "b.go", "_origin": "ast"}),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
fn partners(
    root: &Path,
    files: &[(&str, &str)],
    nodes: &[Value],
    edges: &[Value],
    targets: &[&str],
    already: &[&str],
) -> Vec<String> {
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let code: Vec<PathBuf> = files
        .iter()
        .filter(|(r, _)| r.ends_with(".go"))
        .map(|(r, _)| root.join(r))
        .collect();
    let identity = |sf: &str| -> Option<String> {
        let p = Path::new(sf);
        Some(
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            }
            .to_string_lossy()
            .replace('\\', "/"),
        )
    };
    let found = graphicle::watch::go_package_partners(
        &targets.iter().map(|t| root.join(t)).collect::<Vec<_>>(),
        &BTreeSet::new(),
        &code,
        nodes,
        edges,
        &identity,
        &|_| false,
        &already.iter().map(|t| root.join(t)).collect::<Vec<_>>(),
    );
    let mut out: Vec<String> = found
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    out.sort();
    out
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

#[test]
fn edit_that_keeps_declarations_widens_nothing() {
    let (_d, root) = root();
    let (nodes, edges) = stored();
    let edited = format!("{BASE}// edited\n");
    let files = [("a.go", edited.as_str()), ("b.go", EMBED)];
    assert!(partners(&root, &files, &nodes, &edges, &["a.go"], &[]).is_empty());
}

#[test]
fn edit_that_drops_a_referenced_type_widens_to_its_referrer() {
    let (_d, root) = root();
    let (nodes, edges) = stored();
    let files = [("a.go", OTHER), ("b.go", EMBED)];
    assert_eq!(
        partners(&root, &files, &nodes, &edges, &["a.go"], &[]),
        ["b.go"]
    );
}

#[test]
fn other_directory_and_non_go_files_are_not_widened() {
    let (_d, root) = root();
    let (nodes, edges) = stored();
    let mut edge = edges[0].clone();
    edge["source_file"] = json!("q/b.go");
    let files = [("a.go", OTHER), ("q/b.go", EMBED)];
    assert!(partners(&root, &files, &nodes, &[edge], &["a.go"], &[]).is_empty());
}

#[test]
fn go_declared_names() {
    let cases: [(&str, &[&str]); 8] = [
        (
            "type Base struct{}\n\nfunc (b *Base) Hello() int { return 1 }\nfunc F[T any](x T) {}\n",
            &["Base", "Hello", "F"],
        ),
        // Struct fields inside a type group are not declarations.
        (
            "type (\n\tBase struct {\n\t\tOther int\n\t}\n\tG[T any] struct{}\n\tA = int; B int\n)\n",
            &["Base", "G", "A", "B"],
        ),
        ("type I interface {\n\tM()\n}\n", &["I"]),
        // Comments and literals hide nothing and declare nothing.
        ("/*\ntype Base struct{}\n*/\nfunc f() {}\n", &["f"]),
        (
            "// type Base int\nvar s = \"\\ntype Str int\"\nvar r = `\ntype Raw int\n`\nfunc f() {}\n",
            &["f"],
        ),
        (
            "type \u{c4}rger struct{}\nfunc \u{f1}() {}\n",
            &["\u{c4}rger", "\u{f1}"],
        ),
        ("  type Base struct{}\n\tfunc Run() {}\n", &["Base", "Run"]),
        // A function literal and a type local to a function are not
        // package-level.
        ("var h = func() int { type Local int; return 1 }\n", &[]),
    ];
    for (source, expected) in cases {
        let (_d, root) = root();
        let path = root.join("a.go");
        fs::write(&path, format!("package ex\n\n{source}")).unwrap();
        let expected = expected
            .iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            graphicle::watch::go_declared_names(&path),
            expected,
            "{source}"
        );
    }
}

#[test]
fn file_node_does_not_count_as_a_dropped_declaration() {
    let (_d, root) = root();
    let (mut nodes, _) = stored();
    nodes.push(json!({"id": "a", "label": "a.go", "source_file": "a.go"}));
    let edges = vec![
        json!({"source": "proj_child", "target": "a", "relation": "references",
                            "confidence": "EXTRACTED", "source_file": "b.go", "_origin": "ast"}),
    ];
    let edited = format!("{BASE}// edited\n");
    let files = [("a.go", edited.as_str()), ("b.go", EMBED)];
    assert!(partners(&root, &files, &nodes, &edges, &["a.go"], &[]).is_empty());
}

#[test]
fn unchanged_importer_in_the_run_is_not_a_changed_file() {
    // c.go is re-extracted by another pass but did not change: it must not
    // be read as declaring or dropping anything, nor be widened again.
    let (_d, root) = root();
    let (nodes, edges) = stored();
    let edited = format!("{BASE}// edited\n");
    let files = [("a.go", edited.as_str()), ("b.go", EMBED), ("c.go", OTHER)];
    assert!(partners(&root, &files, &nodes, &edges, &["a.go"], &["a.go", "c.go"]).is_empty());
}

// `render/data.go` and the `Data` it declares share the id `render_data`
// (a Go type's id holds its package folder). When an update re-extracted the
// file, the type's node came back as a second copy of the file's, and the
// type was gone from the graph.
#[test]
fn a_type_named_as_its_file_survives_an_incremental_run() {
    let data = "package render\n\ntype Data struct{}\n\nfunc (d Data) Write() {}\n";
    let other = "package render\n\nfunc use(d Data) { d.Write() }\n";
    let before = [
        ("go.mod", Some(GO_MOD)),
        ("render/data.go", Some(data)),
        ("render/other.go", Some(other)),
    ];
    let edited = format!("{data}\nfunc more() {{}}\n");
    let labels = |project: &Path| -> BTreeSet<(String, String)> {
        let graph: Value = serde_json::from_str(
            &fs::read_to_string(project.join(".graphicle/graph.json")).unwrap(),
        )
        .unwrap();
        graph["nodes"]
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
    };
    for command in ["extract", "update"] {
        let (_d, base) = root();
        let incremental = base.join("incremental/ex");
        apply(&incremental, &before);
        cli(&incremental, command);
        apply(&incremental, &[("render/data.go", Some(&edited))]);
        cli(&incremental, command);
        let full = base.join("full/ex");
        apply(&full, &before);
        apply(&full, &[("render/data.go", Some(&edited))]);
        cli(&full, command);
        let found = labels(&incremental);
        assert!(
            found.contains(&("render_data".to_string(), "Data".to_string())),
            "{command}: {found:?}"
        );
        assert_eq!(found, labels(&full), "{command}");
    }
}
