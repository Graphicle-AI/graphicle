// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_dts_extensionless_import.py
//! Extensionless TypeScript imports resolve to declaration files
//! (Graphify 0.9.121: da0bf2e7, ecb8537b, 77795cea, #5472).
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::resolution_js::{resolve_js_import_path, resolve_workspace_import};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn run(paths: &[PathBuf], root: &Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn importer_edges<'v>(result: &'v Value, source_file: &str) -> Vec<&'v Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source_file"] == source_file && e["relation"] == "imports_from")
        .collect()
}

fn file_node(result: &Value, source_file: &str) -> String {
    let name = Path::new(source_file)
        .file_name()
        .unwrap()
        .to_string_lossy();
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["source_file"] == source_file && n["label"] == name.as_ref())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn cli(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// The issue's alias and relative imports reach the declaration, and
/// `affected` on it lists both importers. Upstream wrote graph.json from
/// `build_from_json`; here the CLI builds it.
#[test]
fn issue_alias_and_relative_imports_reach_affected_cli() {
    let (_dir, root) = tmp();
    write(
        &root.join("tsconfig.json"),
        "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"#app/*\":[\"src/*\"]}}}",
    );
    let declaration = write(
        &root.join("src/types/api.d.ts"),
        "export interface Api { id: string }\n",
    );
    let alias = write(
        &root.join("src/view.ts"),
        "import type { Api } from '#app/types/api';\n",
    );
    let relative = write(
        &root.join("src/rel.ts"),
        "import type { Api } from './types/api';\n",
    );
    let result = run(&[alias, relative, declaration], &root);
    let target = file_node(&result, "src/types/api.d.ts");
    for source in ["src/view.ts", "src/rel.ts"] {
        let targets = importer_edges(&result, source)
            .iter()
            .map(|e| e["target"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(targets, std::slice::from_ref(&target), "{source}");
    }
    let r = cli(&[
        "extract",
        root.to_str().unwrap(),
        "--code-only",
        "--no-cluster",
    ]);
    assert_eq!(r.exit_code, 0, "{}{}", r.stdout, r.stderr);
    let graph = root.join(".graphicle/graph.json");
    let r = cli(&[
        "affected",
        "src/types/api.d.ts",
        "--relation",
        "imports_from",
        "--graph",
        graph.to_str().unwrap(),
    ]);
    assert_eq!(r.exit_code, 0, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("view.ts"), "{}", r.stdout);
    assert!(r.stdout.contains("rel.ts"), "{}", r.stdout);
}

#[test]
fn existing_implementation_keeps_precedence() {
    for ext in [".ts", ".tsx", ".js", ".mjs", ".svelte"] {
        let (_dir, root) = tmp();
        let implementation = write(&root.join(format!("api{ext}")), "");
        write(&root.join("api.d.ts"), "");
        assert_eq!(
            resolve_js_import_path(&root.join("api")),
            implementation,
            "{ext}"
        );
    }
}

#[test]
fn directory_index_keeps_precedence_over_sibling_declaration() {
    let (_dir, root) = tmp();
    let index = write(&root.join("api/index.ts"), "");
    write(&root.join("api.d.ts"), "");
    assert_eq!(resolve_js_import_path(&root.join("api")), index);
}

#[test]
fn named_type_import_reaches_declaration_symbol() {
    let (_dir, root) = tmp();
    let importer = write(
        &root.join("src/entry.ts"),
        "import type { Api } from './api';\n",
    );
    let declaration = write(&root.join("src/api.d.ts"), "export interface Api {}\n");
    let result = run(&[importer, declaration], &root);
    let target = format!("{}_api", file_node(&result, "src/api.d.ts"));
    assert!(result["edges"].as_array().unwrap().iter().any(|e| {
        e["source_file"] == "src/entry.ts" && e["relation"] == "imports" && e["target"] == target
    }));
}

#[test]
fn declaration_directory_index_resolves() {
    let (_dir, root) = tmp();
    let declaration_index = write(&root.join("api/index.d.ts"), "");
    assert_eq!(resolve_js_import_path(&root.join("api")), declaration_index);
}

#[test]
fn missing_import_stays_external() {
    let (_dir, root) = tmp();
    let importer = write(
        &root.join("src/entry.ts"),
        "import type { Api } from './missing';\n",
    );
    let result = run(&[importer], &root);
    let edges = importer_edges(&result, "src/entry.ts");
    assert!(edges[0]["target"].as_str().unwrap().starts_with("ref_"));
}

#[test]
fn explicit_js_specifier_does_not_resolve_to_declaration() {
    let (_dir, root) = tmp();
    let importer = write(&root.join("src/entry.ts"), "import './api.js';\n");
    let declaration = write(&root.join("src/api.d.ts"), "");
    let result = run(&[importer, declaration], &root);
    assert_eq!(
        importer_edges(&result, "src/entry.ts")[0]["target"],
        "ref_api_js"
    );
}

#[test]
fn dynamic_import_links_to_declaration() {
    let (_dir, root) = tmp();
    let importer = write(
        &root.join("src/entry.ts"),
        "export async function load() { return import('./api'); }\n",
    );
    let declaration = write(&root.join("src/api.d.ts"), "");
    let result = run(&[importer, declaration], &root);
    let target = file_node(&result, "src/api.d.ts");
    assert!(
        importer_edges(&result, "src/entry.ts")
            .iter()
            .any(|e| e["deferred"] == true && e["target"] == target.as_str())
    );
}

fn workspace(root: &Path, main: &str) -> PathBuf {
    fs::create_dir_all(root.join("apps/app")).unwrap();
    let package = root.join("packages/lib");
    fs::create_dir_all(package.join("lib")).unwrap();
    write(
        &root.join("package.json"),
        "{\"workspaces\":[\"apps/*\",\"packages/*\"]}",
    );
    write(
        &package.join("package.json"),
        &format!("{{\"name\":\"@demo/lib\",\"main\":\"{main}\"}}"),
    );
    package
}

#[test]
fn workspace_source_wins_over_declaration_fallback() {
    for main in ["./lib/index", "./lib"] {
        let (_dir, root) = tmp();
        let package = workspace(&root, main);
        write(&package.join("lib/index.d.ts"), "");
        let source = write(&package.join("src/index.ts"), "");
        assert_eq!(
            resolve_workspace_import("@demo/lib", &root.join("apps/app")),
            Some(source),
            "{main}"
        );
    }
}

#[test]
fn workspace_declaration_is_used_when_there_is_no_source() {
    let (_dir, root) = tmp();
    let package = workspace(&root, "./lib");
    let declaration = write(&package.join("lib/index.d.ts"), "");
    assert_eq!(
        resolve_workspace_import("@demo/lib", &root.join("apps/app")),
        Some(declaration)
    );
}

#[test]
fn workspace_explicit_declaration_entry_keeps_base_target() {
    let (_dir, root) = tmp();
    let package = workspace(&root, "./lib/index.d.ts");
    let declaration = write(&package.join("lib/index.d.ts"), "");
    write(&package.join("src/index.ts"), "");
    assert_eq!(
        resolve_workspace_import("@demo/lib", &root.join("apps/app")),
        Some(declaration)
    );
}
