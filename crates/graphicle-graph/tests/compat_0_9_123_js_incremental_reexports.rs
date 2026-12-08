// Adapted from Graphify 0.9.123 (2ee82fff, #5595), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_js_incremental_reexports.py
//! Caller-only rebuilds resolve calls through unchanged TypeScript barrels:
//! the incremental run reads the export facts of the unchanged modules the
//! changed caller reaches, and its result equals a full build's.
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn write_corpus(root: &Path, local_binding: bool) -> PathBuf {
    let bridge = if local_binding {
        "import { createStore as imported } from \"./index\";\n\
         const local = imported;\n\
         export { local as openStore };\n"
    } else {
        "export { createStore as openStore } from \"./index\";\n"
    };
    let files = [
        (
            "store.ts",
            "export interface Store { save(): void; }\nexport function createStore() {}\n",
        ),
        ("index.ts", "export * from \"./store\";\n"),
        ("bridge.ts", bridge),
        (
            "decoy.ts",
            "export function createStore() {}\nexport function openStore() {}\n",
        ),
        (
            "main.ts",
            "import { openStore } from \"./bridge\";\n\
             import type { Store } from \"./index\";\n\
             export function run(store: Store) {\n  openStore();\n  store.save();\n}\n",
        ),
    ];
    for (name, body) in files {
        fs::write(root.join(name), body).unwrap();
    }
    root.join("main.ts")
}

fn base_name(v: &Value) -> String {
    let file = v.as_str().unwrap_or("");
    file.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

type Call = (String, String, String, String, String);

fn calls(root: &Path) -> Vec<Call> {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect::<BTreeMap<_, _>>();
    let links = graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap();
    let mut out: Vec<Call> = links
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && nodes[e["source"].as_str().unwrap()]["label"] == "run()"
        })
        .map(|e| {
            let target = nodes[e["target"].as_str().unwrap()];
            (
                target["label"].as_str().unwrap().to_string(),
                base_name(&target["source_file"]),
                base_name(&e["source_file"]),
                e["source_location"].as_str().unwrap_or("").to_string(),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn expected(line: usize) -> Vec<Call> {
    vec![
        (
            ".save()".into(),
            "store.ts".into(),
            "main.ts".into(),
            format!("L{}", line + 1),
            "INFERRED".into(),
        ),
        (
            "createStore()".into(),
            "store.ts".into(),
            "main.ts".into(),
            format!("L{line}"),
            "EXTRACTED".into(),
        ),
    ]
}

fn watch_rebuild(root: &Path, changed: Option<&Path>, force: bool) {
    let result = watch::rebuild(
        root,
        &RebuildOptions {
            changed_paths: changed.map(|c| vec![c.to_path_buf()]),
            force,
            acquire_lock: false,
            no_cluster: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.success);
}

fn cli(root: &Path, force: bool) {
    let mut args = vec!["extract", root.to_str().unwrap(), "--code-only"];
    if force {
        args.push("--force");
    }
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
}

fn edit(caller: &Path) {
    let text = fs::read_to_string(caller).unwrap();
    fs::write(caller, format!("// caller edit\n{text}")).unwrap();
}

#[test]
fn caller_only_edit_preserves_calls_through_unchanged_barrels() {
    for runner in ["cli", "watcher"] {
        for local_binding in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("corpus");
            fs::create_dir(&root).unwrap();
            let caller = write_corpus(&root, local_binding);
            let rebuild = |force: bool| {
                if runner == "cli" {
                    cli(&root, force)
                } else {
                    watch_rebuild(&root, None, force)
                }
            };
            rebuild(false);
            assert_eq!(calls(&root), expected(4), "{runner} {local_binding}");
            // Shift both call sites so a preserved edge with stale
            // provenance fails too.
            edit(&caller);
            if runner == "watcher" {
                watch_rebuild(&root, Some(&caller), false);
            } else {
                cli(&root, false);
            }
            let incremental = calls(&root);
            rebuild(true);
            assert_eq!(calls(&root), expected(5), "{runner} {local_binding}");
            assert_eq!(incremental, calls(&root), "{runner} {local_binding}");
        }
    }
}

#[test]
fn caller_edit_cannot_resolve_through_deleted_reexport_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("corpus");
    fs::create_dir(&root).unwrap();
    let caller = write_corpus(&root, false);
    watch_rebuild(&root, None, false);
    assert_eq!(calls(&root), expected(4));
    fs::remove_file(root.join("store.ts")).unwrap();
    edit(&caller);
    watch_rebuild(&root, Some(&caller), false);
    assert_eq!(calls(&root), Vec::<Call>::new());
}
