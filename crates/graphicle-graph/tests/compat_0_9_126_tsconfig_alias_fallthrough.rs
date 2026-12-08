// Adapted from Graphify 0.9.126, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_js_import_resolution.py
//! A tsconfig `paths` alias whose targets all miss falls through to
//! workspace packages; an alias with a real target still wins (Graphify
//! 0.9.126, 9d3b80e1, #5714).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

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
        .unwrap_or_else(|| panic!("no file node for {source_file}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn has_edge(result: &Value, source: &str, target: &str) -> bool {
    let (source, target) = (file_node(result, source), file_node(result, target));
    result["edges"].as_array().unwrap().iter().any(|e| {
        e["source"] == source.as_str()
            && e["target"] == target.as_str()
            && e["relation"] == "imports_from"
    })
}

/// The workspace of upstream's `_write_catch_all_alias_workspace`.
fn workspace(root: &Path, alias_target: &str) -> (PathBuf, PathBuf) {
    write(
        &root.join("package.json"),
        r#"{"private": true, "workspaces": ["apps/*", "packages/*"]}"#,
    );
    write(
        &root.join("packages/shared/package.json"),
        r#"{"name": "@acme/shared", "exports": {"./util": "./src/util.ts"}}"#,
    );
    let target = write(
        &root.join("packages/shared/src/util.ts"),
        "export function formatPrice(n: number) { return `$${n}`; }\n",
    );
    write(
        &root.join("apps/web/tsconfig.json"),
        &format!(
            r#"{{"compilerOptions": {{"paths": {{"@/*": ["./*"], "*": ["{alias_target}"]}}}}}}"#
        ),
    );
    let importer = write(
        &root.join("apps/web/page.ts"),
        "import { formatPrice } from '@acme/shared/util';\n\
         export const label = () => formatPrice(1);\n",
    );
    (target, importer)
}

#[test]
fn tsconfig_alias_with_missing_target_falls_through_to_workspace_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (target, importer) = workspace(&root, "./*");
    let result = run(&[target, importer], &root);
    assert!(
        has_edge(&result, "apps/web/page.ts", "packages/shared/src/util.ts"),
        "{:#}",
        result["edges"]
    );
    let page = file_node(&result, "apps/web/page.ts");
    let util = file_node(&result, "packages/shared/src/util.ts");
    let calls: Vec<(&str, &str)> = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (e["source"].as_str().unwrap(), e["target"].as_str().unwrap()))
        .collect();
    assert!(
        calls.iter().any(|(s, t)| s.starts_with(&page)
            && t.ends_with("formatprice")
            && t.starts_with(&util)),
        "{calls:?}"
    );
}

#[test]
fn tsconfig_alias_with_existing_target_still_beats_workspace_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (target, importer) = workspace(&root, "./vendor/*");
    let local = write(
        &root.join("apps/web/vendor/@acme/shared/util.ts"),
        "export function formatPrice(n: number) { return String(n); }\n",
    );
    let result = run(&[target, local, importer], &root);
    assert!(has_edge(
        &result,
        "apps/web/page.ts",
        "apps/web/vendor/@acme/shared/util.ts"
    ));
    assert!(!has_edge(
        &result,
        "apps/web/page.ts",
        "packages/shared/src/util.ts"
    ));
}
