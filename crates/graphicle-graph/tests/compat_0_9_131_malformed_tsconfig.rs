// Adapted from Graphify 0.9.131 (e2f35cde, #6054), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_jsconfig_baseurl.py
//! A tsconfig whose top level, compilerOptions, baseUrl or paths is null or
//! of the wrong JSON type is read as no aliases and no baseUrl: extraction
//! goes on and a relative import still resolves. (Graphicle reads the
//! config through JSON values, which already gave this; the tests pin it.)
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::resolution_js::{load_tsconfig_aliases, load_tsconfig_base_url};
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

#[test]
fn malformed_tsconfig_fails_closed() {
    for config in [
        "[]",
        "null",
        "{ \"compilerOptions\": null }",
        "{ \"compilerOptions\": [] }",
        "{ \"compilerOptions\": { \"baseUrl\": 123 } }",
        "{ \"compilerOptions\": { \"baseUrl\": null } }",
        "{ \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": [] } }",
        "{ \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": null } }",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root.join("tsconfig.json"), &format!("{config}\n"));
        let local = write(&root.join("packs/Local.js"), "export default 1;\n");
        let main = write(
            &root.join("packs/main.js"),
            "import L from './Local.js';\nexport default L;\n",
        );
        assert!(
            load_tsconfig_aliases(&root.join("packs")).is_empty(),
            "{config}"
        );
        // Only a string baseUrl is one; the malformed `paths` beside a valid
        // baseUrl leave it standing.
        assert_eq!(
            load_tsconfig_base_url(&root.join("packs")).is_some(),
            config.contains("\"baseUrl\": \".\""),
            "{config}"
        );
        let r = extract(
            &[main],
            &ExtractOptions {
                cache_root: Some(root.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let local_id = graphicle::extractors::base::make_id([local.to_string_lossy().as_ref()]);
        let targets: Vec<&str> = r["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["target"].as_str())
            .collect();
        assert!(
            targets
                .iter()
                .any(|t| *t == local_id || t.ends_with("local_js") || t.contains("local")),
            "{config}: {targets:?}"
        );
    }
}
