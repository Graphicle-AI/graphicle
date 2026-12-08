// Adapted from Graphify 0.9.124 (937a7cf7, #5636), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_js_incremental_barrel_retarget.py
//! An update that edits, creates, stops or removes a JS/TS barrel
//! re-extracts the unchanged files importing through it, so their edges
//! match a full build of the same tree.
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn run(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Edge = (String, String, String, String);

fn edges(project: &Path) -> BTreeSet<Edge> {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|e| {
            (
                text(&e["source"]),
                text(&e["target"]),
                text(&e["relation"]),
                text(&e["confidence"]),
            )
        })
        .collect()
}

fn write_tree(root: &Path, barrel_target: &str) {
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(root.join("lib/x.ts"), "export function x() { return 1; }\n").unwrap();
    fs::write(root.join("lib/z.ts"), "export function x() { return 9; }\n").unwrap();
    fs::write(
        root.join("lib/index.ts"),
        format!("export * from './{barrel_target}';\n"),
    )
    .unwrap();
    fs::write(
        root.join("app.ts"),
        "import { x } from './lib';\nexport function main() { return x(); }\n",
    )
    .unwrap();
}

fn write_nested_tree(root: &Path, barrel_target: &str) {
    write_tree(root, barrel_target);
    fs::write(root.join("api.ts"), "export * from './lib';\n").unwrap();
    fs::write(
        root.join("app.ts"),
        "import { x } from './api';\nexport function main() { return x(); }\n",
    )
    .unwrap();
}

fn no_app_edge_to_x(got: &BTreeSet<Edge>) -> bool {
    !got.iter()
        .any(|e| e.1 == "lib_x_x" && e.0.starts_with("app"))
}

fn calls_z(want: &BTreeSet<Edge>) -> bool {
    want.contains(&(
        "app_main".into(),
        "lib_z_x".into(),
        "calls".into(),
        "EXTRACTED".into(),
    ))
}

#[test]
fn retargeted_barrel_matches_full_build() {
    let writers: [fn(&Path, &str); 2] = [write_tree, write_nested_tree];
    for command in ["update", "extract"] {
        for (i, writer) in writers.iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            writer(&incremental, "x");
            run(&incremental, command);
            fs::write(incremental.join("lib/index.ts"), "export * from './z';\n").unwrap();
            run(&incremental, command);
            let full = base.join("full");
            writer(&full, "z");
            run(&full, command);
            let (got, want) = (edges(&incremental), edges(&full));
            assert!(calls_z(&want), "{command} {i}: {want:?}");
            assert!(no_app_edge_to_x(&got), "{command} {i}: {got:?}");
            assert_eq!(got, want, "{command} {i}");
        }
    }
}

#[test]
fn module_that_first_becomes_a_barrel_matches_full_build() {
    // Comments between the re-export's tokens must not hide it (Graphify
    // 0.9.126, 572907f8).
    for reexport in [
        "export * from './z';",
        "export /* barrel */ * from './z';",
        "export // barrel\n* from './z';",
        "export { x } /* from z */ from './z';",
    ] {
        for command in ["update", "extract"] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write_tree(&incremental, "x");
            fs::write(
                incremental.join("lib/index.ts"),
                "export function x() { return 1; }\n",
            )
            .unwrap();
            run(&incremental, command);
            fs::write(incremental.join("lib/index.ts"), format!("{reexport}\n")).unwrap();
            run(&incremental, command);
            let full = base.join("full");
            write_tree(&full, "z");
            fs::write(full.join("lib/index.ts"), format!("{reexport}\n")).unwrap();
            run(&full, command);
            let (got, want) = (edges(&incremental), edges(&full));
            assert!(calls_z(&want), "{command} {reexport:?}: {want:?}");
            assert_eq!(got, want, "{command} {reexport:?}");
        }
    }
}

#[test]
fn barrel_that_stops_reexporting_matches_full_build() {
    let local = "export function x() { return 5; }";
    for command in ["update", "extract"] {
        for reexport in [
            "export * from './x';",
            "export { x } from './x';",
            "export * as ns from './x';",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let write = |root: &Path, index: &str| {
                write_tree(root, "x");
                fs::write(root.join("lib/index.ts"), format!("{index}\n")).unwrap();
            };
            let incremental = base.join("incremental");
            write(&incremental, reexport);
            run(&incremental, command);
            fs::write(incremental.join("lib/index.ts"), format!("{local}\n")).unwrap();
            run(&incremental, command);
            let full = base.join("full");
            write(&full, local);
            run(&full, command);
            let (got, want) = (edges(&incremental), edges(&full));
            assert!(no_app_edge_to_x(&got), "{command} {reexport}: {got:?}");
            assert_eq!(got, want, "{command} {reexport}");
        }
    }
}

#[test]
fn barrel_only_the_graph_still_names_matches_full_build() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let incremental = base.join("incremental");
    write_tree(&incremental, "x");
    run(&incremental, "extract");
    let manifest_path = incremental.join(".graphicle/manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert!(
        manifest
            .as_object_mut()
            .unwrap()
            .shift_remove("lib/index.ts")
            .is_some(),
        "{manifest}"
    );
    fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();
    fs::remove_file(incremental.join("lib/index.ts")).unwrap();
    run(&incremental, "extract");
    let full = base.join("full");
    write_tree(&full, "x");
    fs::remove_file(full.join("lib/index.ts")).unwrap();
    run(&full, "extract");
    let (got, want) = (edges(&incremental), edges(&full));
    assert!(no_app_edge_to_x(&got), "{got:?}");
    assert_eq!(got, want);
}
