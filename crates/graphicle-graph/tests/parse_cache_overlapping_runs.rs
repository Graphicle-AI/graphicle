//! An extraction that overlaps another in the same process (a library
//! caller, a resident server, a parallel test) reads every file as it is
//! when the extraction runs. The run-scoped source and tree cache is shared
//! while any run is active; before the fix, an incremental run that began
//! while another was active re-used the bytes the earlier run cached, so a
//! barrel edited in between kept its old re-export edge.
use graphicle::extractors::parse_cache::RunScope;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn run(project: &Path) {
    let args = [
        "extract",
        project.to_str().unwrap(),
        "--code-only",
        "--no-cluster",
    ];
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
}

fn edges(project: &Path) -> BTreeSet<(String, String, String)> {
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
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect()
}

fn write_tree(root: &Path, index: &str) {
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(root.join("lib/x.ts"), "export function x() { return 1; }\n").unwrap();
    fs::write(root.join("lib/index.ts"), index).unwrap();
    fs::write(
        root.join("app.ts"),
        "import { x } from './lib';\nexport function main() { return x(); }\n",
    )
    .unwrap();
}

#[test]
fn an_edit_between_runs_is_seen_while_another_run_is_active() {
    let local = "export function x() { return 5; }\n";
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let incremental = base.join("incremental");
    write_tree(&incremental, "export * from './x';\n");
    // Another run stays active across both extractions.
    let other = RunScope::begin();
    run(&incremental);
    fs::write(incremental.join("lib/index.ts"), local).unwrap();
    run(&incremental);
    drop(other);
    let full = base.join("full");
    write_tree(&full, local);
    run(&full);
    let (got, want) = (edges(&incremental), edges(&full));
    assert!(
        !got.iter().any(|e| e.2 == "re_exports"),
        "stale re-export: {got:?}"
    );
    assert_eq!(got, want);
}
