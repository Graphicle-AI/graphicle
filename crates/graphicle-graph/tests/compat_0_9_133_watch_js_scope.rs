// Adapted from Graphify 0.9.133 (b160ba4d, #6200; ec8d95f9, #6260),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_update_js_resolution_inputs.py,
// tests/test_extract_js_resolution_inputs.py
//! A changed JS/TS resolution input (`package.json`, a tsconfig, a lock
//! file) re-resolves only the repository around it when nothing outside can
//! depend on it, and a source that never parses does not stop the manifest
//! from recording the refresh. Upstream records the batches handed to
//! `extract`; the port reads the update's report and the graph instead.
mod compat133;
use compat133::*;
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const FULL: &str = "JS/TS resolution inputs changed; rebuilding the full code graph.";

fn rebuild(root: &Path, incremental: bool) -> Vec<String> {
    let options = RebuildOptions {
        acquire_lock: false,
        no_cluster: true,
        incremental,
        ..Default::default()
    };
    let result = watch::rebuild(root, &options).unwrap();
    assert!(result.success, "{:?}", result.messages);
    result.messages
}

fn scoped(roots: usize, files: usize) -> String {
    format!(
        "Incremental: JS/TS resolution inputs changed in {roots} root(s); re-extracting {files} of "
    )
}

fn reports(messages: &[String], text: &str) -> bool {
    messages.iter().any(|m| m.starts_with(text))
}

/// A project with these files, built once in full, then updated after
/// `edit`: the update's messages. The graph must equal a full build's.
fn update_after(files: &[(&str, &str)], edit: &[(&str, Option<&str>)]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, full) = (base.join("incremental/app"), base.join("full/app"));
    for project in [&root, &full] {
        for (rel, text) in files {
            apply(project, &[(*rel, Some(*text))]);
        }
    }
    rebuild(&root, false);
    apply(&root, edit);
    apply(&full, edit);
    let messages = rebuild(&root, true);
    rebuild(&full, false);
    assert_eq!(shape(&root), shape(&full));
    // Nothing is left to update.
    let again = rebuild(&root, true);
    assert!(
        !reports(&again, "Incremental") && !reports(&again, FULL),
        "{again:?}"
    );
    messages
}

const LOCK: &str = "{\"lockfileVersion\": 3}\n";
const INDEX: &str = "export function run() {}\n";

#[test]
fn update_scopes_a_resolution_input_change_to_the_enclosing_root() {
    let files = [
        ("repo-a/package.json", "{\"name\": \"repo-a\"}"),
        ("repo-a/package-lock.json", LOCK),
        ("repo-a/index.ts", INDEX),
        ("repo-b/package.json", "{\"name\": \"repo-b\"}"),
        ("repo-b/package-lock.json", LOCK),
        ("repo-b/index.ts", INDEX),
        ("repo-b/helper.py", "def greet():\n    return 1\n"),
    ];
    let package = (
        "repo-a/package.json",
        Some("{\"name\": \"repo-a\", \"version\": \"1.0.0\"}"),
    );
    // package.json and index.ts of repo-a, nothing of repo-b.
    let messages = update_after(&files, &[package]);
    assert!(reports(&messages, &scoped(1, 2)), "{messages:?}");
    // An unrelated edit elsewhere is kept.
    let messages = update_after(
        &files,
        &[
            package,
            ("repo-b/helper.py", Some("def greet():\n    return 2\n")),
        ],
    );
    assert!(reports(&messages, &scoped(1, 3)), "{messages:?}");
    // A lock file is no corpus file, and still re-resolves its repository.
    let messages = update_after(
        &files,
        &[(
            "repo-a/package-lock.json",
            Some("{\"lockfileVersion\": 3, \"name\": \"a\"}\n"),
        )],
    );
    assert!(reports(&messages, &scoped(1, 2)), "{messages:?}");
}

#[test]
fn update_scopes_a_nested_package_to_the_workspace_root() {
    let messages = update_after(
        &[
            (
                "monorepo/pnpm-workspace.yaml",
                "packages:\n  - 'packages/*'\n",
            ),
            (
                "monorepo/packages/pkg-a/package.json",
                "{\"name\": \"pkg-a\"}",
            ),
            ("monorepo/packages/pkg-b/index.ts", "export const b = 1;\n"),
            ("other-repo/package-lock.json", LOCK),
            ("other-repo/index.ts", "export const o = 1;\n"),
        ],
        &[(
            "monorepo/packages/pkg-a/package.json",
            Some("{\"name\": \"pkg-a\", \"version\": \"2.0.0\"}"),
        )],
    );
    assert!(reports(&messages, &scoped(1, 2)), "{messages:?}");
}

#[test]
fn a_scoped_update_retargets_the_importers_of_its_root() {
    let paths = |target: &str| {
        json!({"compilerOptions": {"baseUrl": ".", "paths": {"@app/*": [format!("./{target}/*")]}}})
            .to_string()
    };
    let (old, new) = (paths("old"), paths("new"));
    let main =
        "import { target } from \"@app/target\";\nexport function run() { return target(); }\n";
    let target = "export function target() { return 1; }\n";
    let messages = update_after(
        &[
            ("repo/yarn.lock", "# yarn\n"),
            ("repo/tsconfig.json", &old),
            ("repo/main.ts", main),
            ("repo/old/target.ts", target),
            ("repo/new/target.ts", target),
            ("elsewhere/tool.ts", INDEX),
        ],
        &[("repo/tsconfig.json", Some(&new))],
    );
    assert!(reports(&messages, &scoped(1, 4)), "{messages:?}");
}

#[test]
fn update_falls_back_on_a_cross_root_tsconfig_dependency() {
    for config in [
        "{\"extends\": \"../repo-a/tsconfig.base.json\"}",
        "{\"references\": [{\"path\": \"../repo-a/tsconfig.base.json\"}]}",
        "{ not json",
    ] {
        let messages = update_after(
            &[
                ("repo-a/package-lock.json", LOCK),
                ("repo-a/index.ts", INDEX),
                ("repo-a/tsconfig.base.json", "{\"compilerOptions\": {}}\n"),
                ("repo-b/package-lock.json", LOCK),
                ("repo-b/index.ts", INDEX),
                ("repo-b/tsconfig.json", config),
            ],
            &[(
                "repo-a/tsconfig.base.json",
                Some("{\"compilerOptions\": {\"baseUrl\": \".\"}}\n"),
            )],
        );
        assert!(reports(&messages, FULL), "{config}: {messages:?}");
    }
}

/// Graphicle follows a chain of configurations, and reads a reference to a
/// folder whose name starts with `@` as a path.
#[test]
fn update_falls_back_on_an_indirect_tsconfig_dependency() {
    let alias =
        "{\"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"lib\": [\"./lib.ts\"]}}}\n";
    let moved = alias.replace("lib.ts", "index.ts");
    for (repo, link) in [
        (
            "repo-a",
            ("shared/base.json", "{\"extends\": \"../repo-a/tsconfig\"}"),
        ),
        (
            "@repo-a",
            (
                "tsconfig.json",
                "{\"files\": [], \"references\": [{\"path\": \"@repo-a\"}]}",
            ),
        ),
    ] {
        let path = |name: &str| format!("{repo}/{name}");
        let config = path("tsconfig.json");
        let files = [
            (path("package-lock.json"), LOCK),
            (path("index.ts"), INDEX),
            (path("lib.ts"), INDEX),
            (config.clone(), alias),
            (link.0.to_string(), link.1),
            ("repo-b/package-lock.json".into(), LOCK),
            (
                "repo-b/tsconfig.json".into(),
                "{\"extends\": \"../shared/base\"}",
            ),
            (
                "repo-b/index.ts".into(),
                "import { run } from \"lib\";\nexport function go() { run(); }\n",
            ),
        ];
        let files: Vec<(&str, &str)> = files.iter().map(|(p, t)| (p.as_str(), *t)).collect();
        let messages = update_after(&files, &[(&config, Some(&moved))]);
        assert!(reports(&messages, FULL), "{repo}: {messages:?}");
    }
}

#[test]
fn update_falls_back_without_an_enclosing_root_marker() {
    let messages = update_after(
        &[
            ("repo-a/package.json", "{\"name\": \"repo-a\"}"),
            ("repo-a/index.ts", INDEX),
            ("repo-b/package.json", "{\"name\": \"repo-b\"}"),
            ("repo-b/index.ts", INDEX),
        ],
        &[(
            "repo-a/package.json",
            Some("{\"name\": \"repo-a\", \"version\": \"1.0.0\"}"),
        )],
    );
    assert!(reports(&messages, FULL), "{messages:?}");
}

/// `extract ROOT --code-only --out OUT --allow-partial [--no-cluster]`.
fn extract_to(root: &Path, out: &Path, raw: bool) -> (Value, String) {
    let mut args = vec![
        "extract",
        root.to_str().unwrap(),
        "--code-only",
        "--allow-partial",
        "--out",
        out.to_str().unwrap(),
    ];
    if raw {
        args.push("--no-cluster");
    }
    let result = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(result.exit_code, 0, "{}{}", result.stdout, result.stderr);
    (graph(out), format!("{}{}", result.stdout, result.stderr))
}

const REFRESH: &str = "JS/TS resolution inputs changed; re-extracting all code.";
const HELM: &str = "{{- if .Values.enabled }}\nkind: Deployment\n{{- end }}\n";

fn point_to(root: &Path, target: &str) {
    let config = json!({"compilerOptions": {"baseUrl": ".", "paths": {"@ports": [format!("./{target}.ts")]}}});
    fs::write(root.join("tsconfig.json"), config.to_string()).unwrap();
}

fn typescript_project(base: &Path) -> std::path::PathBuf {
    let root = base.join("source");
    for name in ["alpha", "beta"] {
        apply(
            &root,
            &[(
                format!("{name}.ts").as_str(),
                Some(format!("export function read() {{ return \"{name}\"; }}\n").as_str()),
            )],
        );
    }
    apply(
        &root,
        &[(
            "caller.ts",
            Some("import { read } from \"@ports\";\nexport const acquire = () => read();\n"),
        )],
    );
    root
}

/// The file whose `read` the caller calls.
fn called(graph: &Value) -> Vec<String> {
    edges(graph)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["source_file"] == "caller.ts")
        .map(|e| source_of(graph, e["target"].as_str().unwrap()))
        .collect()
}

fn row(out: &Path, name: &str) -> Value {
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(out.join(".graphicle/manifest.json")).unwrap())
            .unwrap();
    manifest
        .as_object()
        .unwrap()
        .iter()
        .find(|(key, _)| key.replace('\\', "/").rsplit('/').next() == Some(name))
        .map(|(_, row)| row.clone())
        .unwrap_or_default()
}

fn stamped(out: &Path, name: &str) -> bool {
    row(out, name)["ast_hash"]
        .as_str()
        .is_some_and(|hash| !hash.is_empty())
}

#[test]
fn extract_saves_the_refresh_when_a_data_file_never_parses() {
    for raw in [false, true] {
        for parsed_before in [false, true] {
            let case = format!("raw={raw} parsed_before={parsed_before}");
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let (root, out) = (typescript_project(&base), base.join("output"));
            let first = if parsed_before { "replicas: 2\n" } else { HELM };
            apply(&root, &[("chart/values.yaml", Some(first))]);
            point_to(&root, "alpha");
            let (graph, _) = extract_to(&root, &out, raw);
            assert_eq!(called(&graph), ["alpha.ts"], "{case}");
            assert_eq!(stamped(&out, "values.yaml"), parsed_before, "{case}");
            let old = row(&out, "tsconfig.json");

            apply(&root, &[("chart/values.yaml", Some(HELM))]);
            point_to(&root, "beta");
            let (graph, output) = extract_to(&root, &out, raw);
            assert!(output.contains(REFRESH), "{case}: {output}");
            assert!(output.contains("values.yaml"), "{case}: {output}");
            assert_eq!(called(&graph), ["beta.ts"], "{case}");
            // The resolver snapshot moved forward; the failed source is
            // tried again.
            assert_ne!(row(&out, "tsconfig.json"), old, "{case}");
            assert!(!stamped(&out, "values.yaml"), "{case}");

            let (graph, output) = extract_to(&root, &out, raw);
            assert!(!output.contains(REFRESH), "{case}: {output}");
            assert!(output.contains("values.yaml"), "{case}: {output}");
            assert_eq!(called(&graph), ["beta.ts"], "{case}");
        }
    }
}

#[test]
fn extract_still_retries_the_refresh_when_a_script_fails() {
    // Nested past the engine's depth limit, so the file fails.
    let broken = format!(
        "export const x = {}1{};\n",
        "[".repeat(3000),
        "]".repeat(3000)
    );
    for raw in [false, true] {
        // A script that parsed before, and one that fails on its first run.
        for target in ["beta", "gamma"] {
            let case = format!("raw={raw} {target}");
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let (root, out) = (typescript_project(&base), base.join("output"));
            apply(&root, &[("values.yaml", Some(HELM))]);
            point_to(&root, "alpha");
            extract_to(&root, &out, raw);
            let snapshot = fs::read(out.join(".graphicle/manifest.json")).unwrap();

            let file = format!("{target}.ts");
            apply(&root, &[(&file, Some(&broken))]);
            point_to(&root, target);
            let (_, output) = extract_to(&root, &out, raw);
            assert!(output.contains(&file), "{case}: {output}");
            assert_eq!(
                fs::read(out.join(".graphicle/manifest.json")).unwrap(),
                snapshot,
                "{case}"
            );

            let fixed = format!("export function read() {{ return \"{target}\"; }}\n");
            apply(&root, &[(&file, Some(&fixed))]);
            let (graph, output) = extract_to(&root, &out, raw);
            assert!(output.contains(REFRESH), "{case}: {output}");
            assert_eq!(called(&graph), [file], "{case}");
        }
    }
}
