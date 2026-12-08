// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_python_local_import_call_shadowing_5421.py and the
// other 0.9.121 test files named at each test.
//! Graphify 0.9.121 behaviour.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(rel, text)| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

/// `_calls_from`: the calls edges whose source carries `label`.
fn calls_from(result: &Value, label: &str) -> Vec<Value> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && nodes
                    .get(e["source"].as_str().unwrap())
                    .is_some_and(|n| n["label"] == label)
        })
        .cloned()
        .collect()
}

// 6383d5bd: a closure keeps an outer function's own local import visible.

#[test]
fn nested_def_still_shadowed_by_an_outer_functions_local_import() {
    let result = run(&[(
        "mod.py",
        "def main():\n    pass\n\n\ndef outer():\n    from absent_external_package import main\n    def inner():\n        return main()\n    return inner\n",
    )]);
    assert!(calls_from(&result, "inner()").is_empty());
}

#[test]
fn nested_def_shadowed_by_an_outer_plain_import_too() {
    let result = run(&[(
        "mod.py",
        "def main():\n    pass\n\n\ndef outer():\n    import absent_external_package as main\n    def inner():\n        return main()\n    return inner\n",
    )]);
    assert!(calls_from(&result, "inner()").is_empty());
}

#[test]
fn a_class_bodys_own_local_import_does_not_shadow_its_methods() {
    let result = run(&[(
        "mod.py",
        "def target():\n    pass\n\n\nclass C:\n    from absent_external_package import target\n\n    def run(self):\n        return target()\n",
    )]);
    let calls = calls_from(&result, ".run()");
    assert_eq!(calls.len(), 1);
    let nodes = nodes(&result);
    let target = &nodes[calls[0]["target"].as_str().unwrap()];
    assert_eq!(target["label"], "target()");
    assert_eq!(target["source_file"], "mod.py");
}

#[test]
fn a_class_bodys_own_direct_code_is_still_shadowed_by_its_own_import() {
    let result = run(&[(
        "mod.py",
        "def target():\n    pass\n\n\nclass C:\n    from absent_external_package import target\n    x = target()\n",
    )]);
    assert!(nodes(&result).values().any(|n| n["label"] == "C"));
    assert!(calls_from(&result, "C").is_empty());
}

// 5867b1f6 (tests/test_incremental_id_collision.py): an incremental update
// gives the same ids as a full build when files collide.

fn cli(project: &std::path::Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Shape = (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<(String, String, String)>,
);

fn shape(project: &std::path::Path) -> Shape {
    let graph: Value = serde_json::from_str(
        &std::fs::read_to_string(project.join(".graphicle/graph.json")).unwrap(),
    )
    .unwrap();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    let links = graph.get("links").or_else(|| graph.get("edges")).unwrap();
    let edges = links
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["relation"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    (nodes, edges)
}

fn write_tree(root: &std::path::Path) {
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "src/math.h",
        "struct point { int x; int y; };\nint add(int a, int b);\n",
    );
    write(
        "src/math.c",
        "#include \"math.h\"\nint add(int a, int b) { return a + b; }\nint twice(int a) { return add(a, a); }\n",
    );
    write(
        "api/index.ts",
        "export class Client { get(): number { return 1 } }\n",
    );
    write(
        "api/index.js",
        "class Client { get() { return 2 } }\nmodule.exports = { Client }\n",
    );
}

fn change(root: &std::path::Path, change: &str) {
    let touch = |rel: &str| {
        let path = root.join(rel);
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("// touched\n");
        std::fs::write(path, text).unwrap();
    };
    match change {
        "edit-c-source" => touch("src/math.c"),
        "edit-js-twin" => touch("api/index.js"),
        "delete-header" => std::fs::remove_file(root.join("src/math.h")).unwrap(),
        "delete-js-twin" => std::fs::remove_file(root.join("api/index.js")).unwrap(),
        _ => std::fs::write(
            root.join("src/math.cpp"),
            "int sub(int a, int b) { return a - b; }\n",
        )
        .unwrap(),
    }
}

#[test]
fn update_matches_full_build_for_colliding_files() {
    for command in ["extract", "update"] {
        for which in [
            "edit-c-source",
            "edit-js-twin",
            "delete-header",
            "delete-js-twin",
            "add-third-sibling",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write_tree(&incremental);
            cli(&incremental, command);
            change(&incremental, which);
            cli(&incremental, command);
            let full = base.join("full");
            write_tree(&full);
            change(&full, which);
            cli(&full, command);
            let (inc_nodes, inc_edges) = shape(&incremental);
            let (full_nodes, full_edges) = shape(&full);
            assert_eq!(
                inc_nodes,
                full_nodes,
                "{command} {which}: only in update {:?}; only in full build {:?}",
                inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
                full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
            );
            assert_eq!(inc_edges, full_edges, "{command} {which}");
        }
    }
}

/// A sourceless base-type node goes with the last file that referenced it.
#[test]
fn update_drops_reference_node_whose_only_referrer_was_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let incremental = base.join("incremental");
    std::fs::create_dir_all(&incremental).unwrap();
    std::fs::write(
        incremental.join("lists.kt"),
        "class LoggingList<T> : MutableList<T> by ArrayList()\n",
    )
    .unwrap();
    std::fs::write(incremental.join("other.kt"), "class Other\n").unwrap();
    cli(&incremental, "update");
    assert!(shape(&incremental).0.contains("mutablelist"));
    std::fs::remove_file(incremental.join("lists.kt")).unwrap();
    cli(&incremental, "update");
    let full = base.join("full");
    std::fs::create_dir_all(&full).unwrap();
    std::fs::copy(incremental.join("other.kt"), full.join("other.kt")).unwrap();
    cli(&full, "update");
    assert_eq!(shape(&incremental), shape(&full));
}

// 1b00dda7 (tests/test_xaml_incremental_codebehind_id.py): re-extracting only
// a XAML file must not put the scan path into node ids.

const XAML: &str = "<Window x:Class=\"GraphifyDemo.MainWindow\"
        xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\"
        xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\"
        Loaded=\"Window_Loaded\">
    <Button x:Name=\"SaveButton\" Content=\"Save\" Click=\"Save_Click\" />
</Window>
";
const CODEBEHIND: &str = "namespace GraphifyDemo {
  public partial class MainWindow {
    void Window_Loaded(object s, object e) {}
    void Save_Click(object s, object e) {}
  }
}
";

fn write_xaml(project: &std::path::Path) {
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(project.join("MainWindow.xaml"), XAML).unwrap();
    std::fs::write(project.join("MainWindow.xaml.cs"), CODEBEHIND).unwrap();
}

#[test]
fn editing_only_the_xaml_keeps_codebehind_ids_relative() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let incremental = base.join("incremental");
    write_xaml(&incremental);
    cli(&incremental, "update");
    let xaml = incremental.join("MainWindow.xaml");
    let touched = std::fs::read_to_string(&xaml).unwrap() + "<!-- touched -->\n";
    std::fs::write(&xaml, &touched).unwrap();
    cli(&incremental, "update");
    let slug = incremental
        .to_string_lossy()
        .trim_matches('/')
        .replace(['/', '-'], "_")
        .to_lowercase();
    let slug = &slug[..slug.len().min(20)];
    let (nodes, edges) = shape(&incremental);
    let leaked = nodes
        .iter()
        .filter(|id| id.contains(slug))
        .collect::<Vec<_>>();
    assert!(leaked.is_empty(), "{leaked:?}");
    let full = base.join("full");
    write_xaml(&full);
    std::fs::write(full.join("MainWindow.xaml"), &touched).unwrap();
    cli(&full, "update");
    assert_eq!((nodes, edges), shape(&full));
}

// 1f606507 (tests/test_decl_def_merge_edge_scope.py): folding a header/impl
// class pair must not drop edges of unrelated files.

fn corpus(root: &std::path::Path) -> Vec<PathBuf> {
    let files = [
        (
            "objc/Widget.h",
            "@interface Widget\n- (void)render;\n@end\n",
        ),
        (
            "objc/Widget.m",
            "#import \"Widget.h\"\n\n@implementation Widget\n- (void)render {\n}\n@end\n",
        ),
        (
            "shader.cu",
            "struct Vec3 {\n    float x;\n    float y;\n};\n",
        ),
        (
            "shader.metal",
            "struct Vec3 {\n    float x;\n    float y;\n};\n",
        ),
        (
            "rec.py",
            "def fact(n):\n    return 1 if n < 2 else n * fact(n - 1)\n",
        ),
    ];
    let mut paths = files
        .iter()
        .map(|(rel, text)| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

fn extract_at(paths: &[PathBuf], root: &std::path::Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn edge_set(result: &Value) -> std::collections::BTreeSet<(String, String, String)> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["relation"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has_edge(
    edges: &std::collections::BTreeSet<(String, String, String)>,
    source: &str,
    target: &str,
    relation: &str,
) -> bool {
    edges.contains(&(source.into(), target.into(), relation.into()))
}

#[test]
fn same_stem_files_keep_their_own_member_edges() {
    for reversed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut paths = corpus(&root);
        if reversed {
            paths.reverse();
        }
        let edges = edge_set(&extract_at(&paths, &root));
        for stem in ["shader_cu", "shader_metal"] {
            let owner = format!("{stem}_shader_vec3");
            assert!(
                has_edge(&edges, &owner, &format!("{owner}_x"), "defines"),
                "{stem}"
            );
            assert!(
                has_edge(&edges, &owner, &format!("{owner}_y"), "defines"),
                "{stem}"
            );
        }
    }
}

#[test]
fn output_does_not_depend_on_input_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = corpus(&root);
    let mut reversed = paths.clone();
    reversed.reverse();
    assert_eq!(
        edge_set(&extract_at(&paths, &root)),
        edge_set(&extract_at(&reversed, &root))
    );
}

#[test]
fn recursive_call_survives_a_header_impl_fold() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let edges = edge_set(&extract_at(&corpus(&root), &root));
    assert!(has_edge(&edges, "rec_fact", "rec_fact", "calls"));
}

#[test]
fn header_impl_pair_is_still_folded_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let result = extract_at(&corpus(&root), &root);
    let widgets = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == "Widget")
        .collect::<Vec<_>>();
    assert_eq!(widgets.len(), 1);
    let id = &widgets[0]["id"];
    let keys = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] == *id || e["target"] == *id)
        .map(|e| {
            (
                e["source"].to_string(),
                e["target"].to_string(),
                e["relation"].to_string(),
                e["context"].to_string(),
            )
        })
        .collect::<Vec<_>>();
    let unique = keys.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys.len(), unique.len());
}
