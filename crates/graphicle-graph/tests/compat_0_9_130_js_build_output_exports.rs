// Adapted from Graphify 0.9.130 (be203183, #5957), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_js_import_resolution.py
//! A workspace export pointing into a dot-prefixed build output folder
//! (`.build/`, `.dist/`, `.out/`) or a `dist/src/` nesting resolves to the
//! source file, not the build artifact.
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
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

const JS_V: &str = "export const v = 1;\n";

/// (id, manifest, built files, source files, import spec, expected target)
type Case = (
    &'static str,
    Value,
    Vec<(&'static str, &'static str)>,
    Vec<(&'static str, &'static str)>,
    &'static str,
    &'static str,
);

#[test]
fn workspace_exports_into_build_output_resolve_to_source() {
    let cases: Vec<Case> = vec![
        (
            "issue_dot_build_root",
            json!({"main": ".build/src/index.js", "types": ".build/src/index.d.ts",
                   "exports": {".": {"types": "./.build/src/index.d.ts", "import": "./.build/src/index.js"}}}),
            vec![
                (".build/src/index.js", JS_V),
                (".build/src/index.d.ts", "export declare const v: number;\n"),
            ],
            vec![("src/index.ts", JS_V)],
            "@scope/lib-a",
            "src/index.ts",
        ),
        (
            "dot_dist_root",
            json!({"exports": {".": {"import": "./.dist/index.js"}}}),
            vec![(".dist/index.js", JS_V)],
            vec![("src/index.ts", JS_V)],
            "@scope/lib-a",
            "src/index.ts",
        ),
        (
            "dot_out_root",
            json!({"exports": {".": {"import": "./.out/index.js"}}}),
            vec![(".out/index.js", JS_V)],
            vec![("src/index.ts", JS_V)],
            "@scope/lib-a",
            "src/index.ts",
        ),
        (
            "dot_build_main_only",
            json!({"main": ".build/src/index.js"}),
            vec![(".build/src/index.js", JS_V)],
            vec![("src/index.ts", JS_V)],
            "@scope/lib-a",
            "src/index.ts",
        ),
        (
            "dot_build_subpath_flat",
            json!({"exports": {"./sub": {"import": "./.build/sub.js"}}}),
            vec![(".build/sub.js", JS_V)],
            vec![("src/sub.ts", JS_V)],
            "@scope/lib-a/sub",
            "src/sub.ts",
        ),
        (
            "dot_build_subpath_nested_src",
            json!({"exports": {"./sub": {"import": "./.build/src/sub.js"}}}),
            vec![(".build/src/sub.js", JS_V)],
            vec![("src/sub.ts", JS_V)],
            "@scope/lib-a/sub",
            "src/sub.ts",
        ),
        (
            "dist_subpath_nested_src",
            json!({"exports": {"./sub": {"import": "./dist/src/sub.js"}}}),
            vec![("dist/src/sub.js", JS_V)],
            vec![("src/sub.ts", JS_V)],
            "@scope/lib-a/sub",
            "src/sub.ts",
        ),
        // Guards that already pass and must keep passing.
        (
            "guard_dot_build_only_no_source",
            json!({"exports": {".": {"import": "./.build/index.js"}}}),
            vec![],
            vec![(".build/index.js", JS_V)],
            "@scope/lib-a",
            ".build/index.js",
        ),
        (
            "guard_tracked_dot_dir_is_source",
            json!({"exports": {".": {"import": "./.generated/index.ts"}}}),
            vec![],
            vec![(".generated/index.ts", JS_V), ("src/index.ts", JS_V)],
            "@scope/lib-a",
            ".generated/index.ts",
        ),
        (
            "guard_plain_dist_root",
            json!({"exports": {".": {"import": "./dist/index.js"}}}),
            vec![("dist/index.js", JS_V)],
            vec![("src/index.ts", JS_V)],
            "@scope/lib-a",
            "src/index.ts",
        ),
    ];
    for (id, manifest, built, src, spec, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'apps/*'\n  - 'packages/*'\n",
        );
        write(&root.join(".gitignore"), ".build\n.dist\n.out\ndist\n");
        let pkg = root.join("packages/lib-a");
        let mut manifest = manifest;
        manifest["name"] = json!("@scope/lib-a");
        write(&pkg.join("package.json"), &manifest.to_string());
        for (rel, text) in &built {
            write(&pkg.join(rel), text);
        }
        let mut paths: Vec<PathBuf> = src
            .iter()
            .map(|(rel, text)| write(&pkg.join(rel), text))
            .collect();
        paths.push(write(
            &root.join("apps/app/src/consumer.ts"),
            &format!("import {{ v }} from '{spec}'\nexport const w = v\n"),
        ));
        let result = extract(
            &paths,
            &ExtractOptions {
                root: Some(root.clone()),
                cache_root: Some(root.clone()),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            has_edge(
                &result,
                "apps/app/src/consumer.ts",
                &format!("packages/lib-a/{expected}")
            ),
            "{id}"
        );
    }
}
