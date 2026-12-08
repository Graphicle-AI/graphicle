// Adapted from Graphify 0.9.123 (01cbc526, fa1cdecf), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_extract_incremental_dynamic_import_stubs.py
//! An incremental `extract` keeps unresolved `import()` targets (#4161):
//! the target's source_file is the specifier, never a scanned file, and a
//! full extract of the same tree keeps it.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

fn extract(root: &Path) {
    let out = graphicle::cli::run(
        &["extract", root.to_str().unwrap(), "--code-only"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
    );
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
}

fn corpus(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("a.ts"), "export function foo() { return 1 }\n").unwrap();
    fs::write(
        root.join("main.ts"),
        "import { foo } from './a';\nexport function run() { return foo(); }\n",
    )
    .unwrap();
    fs::write(
        root.join("dyn.ts"),
        "export async function load() { return await import('left-pad'); }\n",
    )
    .unwrap();
}

type Shape = (BTreeSet<String>, BTreeMap<(String, String, String), usize>);

fn shape(root: &Path) -> Shape {
    let g: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let nodes = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    let mut edges = BTreeMap::new();
    let links = g.get("links").unwrap_or(&g["edges"]);
    for e in links.as_array().unwrap() {
        let key = (
            e["source"].as_str().unwrap().to_string(),
            e["target"].as_str().unwrap().to_string(),
            e["relation"].as_str().unwrap().to_string(),
        );
        *edges.entry(key).or_insert(0) += 1;
    }
    (nodes, edges)
}

#[test]
fn incremental_extract_keeps_dynamic_import_targets() {
    let edits = [
        // dyn.ts is carried over unchanged: nothing re-emits the stub.
        ("a.ts", "export function foo() { return 2 }\n"),
        // dyn.ts is re-extracted and emits the stub again.
        (
            "dyn.ts",
            "export async function load() { const m = await import('left-pad'); return m; }\n",
        ),
    ];
    for (name, text) in edits {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let warm = base.join("warm");
        corpus(&warm);
        extract(&warm);
        let before = shape(&warm);
        let stub = before
            .0
            .iter()
            .find(|id| id.contains("left_pad"))
            .cloned()
            .expect("the full extract keeps the import() target");
        fs::write(warm.join(name), text).unwrap();
        extract(&warm);
        let after = shape(&warm);
        assert!(after.0.contains(&stub), "{name}: {:?}", after.0);
        assert!(
            after
                .1
                .keys()
                .any(|(_, t, r)| *t == stub && r == "dynamic_import"),
            "{name}"
        );
        // Same graph as a cold extract of the edited tree.
        let cold = base.join("cold");
        corpus(&cold);
        fs::write(cold.join(name), text).unwrap();
        extract(&cold);
        let cold_shape = shape(&cold);
        assert_eq!(after.0, cold_shape.0, "{name}");
        assert_eq!(after.1, cold_shape.1, "{name}");
    }
}
