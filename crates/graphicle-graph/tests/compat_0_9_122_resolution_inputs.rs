// Adapted from Graphify 0.9.122 (19de17a1, #5533), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_extract_js_resolution_inputs.py
//! A resolver-only edit (tsconfig paths, a lock file) must refresh the
//! JS/TS edges of unchanged importers on an incremental `extract`, while an
//! ordinary edit stays incremental. Lock files are tracked in the manifest
//! outside the corpus.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn typescript_project(base: &Path) -> PathBuf {
    let root = base.join("source");
    fs::create_dir_all(&root).unwrap();
    for name in ["alpha", "beta"] {
        fs::write(
            root.join(format!("{name}.ts")),
            format!("export function read() {{ return \"{name}\"; }}\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("caller.ts"),
        "import { read } from \"@ports\";\nexport const acquire = () => read();\n",
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        "{\"extends\":\"./tsconfig.base.json\"}",
    )
    .unwrap();
    root
}

fn point_to(root: &Path, target: &str) {
    let config = json!({"compilerOptions": {"baseUrl": ".", "paths": {"@ports": [format!("./{target}.ts")]}}});
    fs::write(root.join("tsconfig.base.json"), config.to_string()).unwrap();
}

/// `extract ROOT --code-only --out OUT [--no-cluster]`: the graph and the
/// command's output.
fn run(root: &Path, out: &Path, raw: bool) -> (Value, String) {
    let mut args = vec![
        "extract".to_string(),
        root.to_string_lossy().into_owned(),
        "--code-only".into(),
        "--out".into(),
        out.to_string_lossy().into_owned(),
    ];
    if raw {
        args.push("--no-cluster".into());
    }
    let result = graphicle::cli::run(&args);
    assert_eq!(result.exit_code, 0, "{}{}", result.stdout, result.stderr);
    let graph =
        serde_json::from_str(&fs::read_to_string(out.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    (graph, result.stdout)
}

fn links(graph: &Value) -> Vec<Value> {
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// (relation, target file) of `caller`'s edges into alpha.ts / beta.ts.
fn local_caller_edges(graph: &Value, caller: &str) -> BTreeSet<(String, String)> {
    let nodes = graph["nodes"].as_array().unwrap();
    let source_of = |id: &Value| {
        nodes
            .iter()
            .find(|n| &n["id"] == id)
            .and_then(|n| n["source_file"].as_str())
            .unwrap_or("")
            .to_string()
    };
    links(graph)
        .iter()
        .filter(|e| e["source_file"] == caller)
        .filter(|e| {
            ["imports_from", "imports", "calls"].contains(&e["relation"].as_str().unwrap_or(""))
        })
        .map(|e| {
            (
                e["relation"].as_str().unwrap().to_string(),
                source_of(&e["target"]),
            )
        })
        .filter(|(_, target)| target == "alpha.ts" || target == "beta.ts")
        .collect()
}

fn all_to(target: &str) -> BTreeSet<(String, String)> {
    ["imports_from", "imports", "calls"]
        .iter()
        .map(|r| (r.to_string(), target.to_string()))
        .collect()
}

fn refreshes_unchanged_typescript_importers(raw: bool, change: &str) {
    let (_d, base) = tmp();
    let root = typescript_project(&base);
    let out = base.join("output");
    if change != "add" {
        point_to(&root, "alpha");
    }
    let (mut prior, _) = run(&root, &out, raw);
    let expected = if change == "add" {
        BTreeSet::new()
    } else {
        all_to("alpha.ts")
    };
    assert_eq!(
        local_caller_edges(&prior, "caller.ts"),
        expected,
        "{change} raw={raw}"
    );
    let semantic_note = json!({
        "id": "design_rationale", "label": "Port design rationale",
        "source_file": "caller.ts", "file_type": "code", "_origin": "semantic",
    });
    prior["nodes"].as_array_mut().unwrap().push(semantic_note);
    fs::write(out.join(".graphicle/graph.json"), prior.to_string()).unwrap();

    if change == "remove" {
        fs::remove_file(root.join("tsconfig.base.json")).unwrap();
    } else {
        point_to(&root, "beta");
    }
    let (warm, _) = run(&root, &out, raw);
    let (clean, _) = run(&root, &base.join("fresh-output"), raw);
    let expected = if change == "remove" {
        BTreeSet::new()
    } else {
        all_to("beta.ts")
    };
    assert_eq!(
        local_caller_edges(&warm, "caller.ts"),
        expected,
        "{change} raw={raw}"
    );
    assert_eq!(
        local_caller_edges(&clean, "caller.ts"),
        expected,
        "{change} raw={raw}"
    );
    assert!(
        warm["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "design_rationale" && n["_origin"] == "semantic"),
        "{change} raw={raw}"
    );
    assert!(!root.join(".graphicle").exists());
}

#[test]
fn extract_refreshes_unchanged_typescript_importers() {
    for raw in [false, true] {
        for change in ["edit", "add", "remove"] {
            refreshes_unchanged_typescript_importers(raw, change);
        }
    }
}

const REFRESH: &str = "JS/TS resolution inputs changed; re-extracting all code.";

/// Upstream records the batches handed to `extract`; the port reads the
/// command's report of a refresh and the manifest instead.
#[test]
fn extract_rechecks_lockfile_but_keeps_ordinary_edits_incremental() {
    let (_d, base) = tmp();
    let root = typescript_project(&base);
    let out = base.join("output");
    point_to(&root, "alpha");
    let lockfile = root.join("pnpm-lock.yaml");
    fs::write(&lockfile, "lockfileVersion: '9.0'\n").unwrap();
    let (first, _) = run(&root, &out, true);
    let manifest = || fs::read_to_string(out.join(".graphicle/manifest.json")).unwrap();
    assert!(manifest().contains("pnpm-lock.yaml"), "{}", manifest());
    // The lock file is tracked, never extracted.
    assert!(!first["nodes"].as_array().unwrap().iter().any(|n| {
        n["source_file"]
            .as_str()
            .is_some_and(|s| s.contains("pnpm-lock"))
    }));

    let (_, stdout) = run(&root, &out, true);
    assert!(!stdout.contains(REFRESH), "{stdout}");

    fs::write(&lockfile, "lockfileVersion: '9.0'\nimporters: {}\n").unwrap();
    let (_, stdout) = run(&root, &out, true);
    assert!(stdout.contains(REFRESH), "{stdout}");
    let (_, stdout) = run(&root, &out, true);
    assert!(!stdout.contains(REFRESH), "{stdout}");

    fs::remove_file(&lockfile).unwrap();
    let (_, stdout) = run(&root, &out, true);
    assert!(stdout.contains(REFRESH), "{stdout}");
    assert!(!manifest().contains("pnpm-lock.yaml"), "{}", manifest());
    let (_, stdout) = run(&root, &out, true);
    assert!(!stdout.contains(REFRESH), "{stdout}");

    fs::write(
        root.join("beta.ts"),
        "export function read() { return \"modified\"; }\n",
    )
    .unwrap();
    let (graph, stdout) = run(&root, &out, true);
    assert!(!stdout.contains(REFRESH), "{stdout}");
    assert_eq!(local_caller_edges(&graph, "caller.ts"), all_to("alpha.ts"));
}

#[test]
fn extract_refreshes_cached_astro_imports() {
    let (_d, base) = tmp();
    let root = typescript_project(&base);
    let out = base.join("output");
    fs::write(
        root.join("page.astro"),
        "---\nimport { read } from \"@ports\";\n---\n<p>{read()}</p>\n",
    )
    .unwrap();
    point_to(&root, "alpha");
    let (prior, _) = run(&root, &out, true);
    assert!(
        local_caller_edges(&prior, "page.astro")
            .contains(&("imports_from".to_string(), "alpha.ts".to_string()))
    );

    point_to(&root, "beta");
    let (warm, _) = run(&root, &out, true);
    let edges = local_caller_edges(&warm, "page.astro");
    assert!(
        edges.contains(&("imports_from".to_string(), "beta.ts".to_string())),
        "{edges:?}"
    );
    assert!(
        !edges.contains(&("imports_from".to_string(), "alpha.ts".to_string())),
        "{edges:?}"
    );
}

#[test]
fn a_lockfile_is_a_resolution_input_outside_the_corpus() {
    let (_d, base) = tmp();
    let root = typescript_project(&base);
    fs::write(root.join("yarn.lock"), "# yarn\n").unwrap();
    fs::write(root.join("Cargo.lock"), "# cargo\n").unwrap();
    let detected = graphicle::detect::Detector::default()
        .detect(&root, &graphicle::detect::DetectOptions::default())
        .unwrap();
    let inputs: Vec<String> = detected["resolution_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            Path::new(v.as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(inputs, ["yarn.lock"]);
    let corpus = detected["files"].to_string();
    assert!(
        !corpus.contains("yarn.lock") && !corpus.contains("Cargo.lock"),
        "{corpus}"
    );
}
