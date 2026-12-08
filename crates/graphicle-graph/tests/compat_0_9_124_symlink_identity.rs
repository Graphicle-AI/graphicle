// Adapted from Graphify 0.9.124 (fbc8a5da), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_extract_symlink_identity.py
//! A symlink extracted together with its target keeps its own source
//! identity, and an import resolved to the target binds the real file.
#![cfg(unix)]
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;

#[test]
fn coextracted_alias_keeps_real_target_ids() {
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(
            root.join("app.py"),
            "from b import beta\ndef main():\n    return beta()\n",
        )
        .unwrap();
        fs::write(root.join("b.py"), "def beta():\n    return 2\n").unwrap();
        std::os::unix::fs::symlink("b.py", root.join("link.py")).unwrap();
        let mut names = vec!["app.py", "b.py", "link.py"];
        if reverse {
            names.reverse();
        }
        let paths: Vec<_> = names.iter().map(|n| root.join(n)).collect();
        // The second run reads the cache the first wrote.
        for _ in 0..2 {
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
            let nodes: BTreeMap<&str, &Value> = result["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| (n["id"].as_str().unwrap(), &n["source_file"]))
                .collect();
            let got: BTreeMap<&str, Option<&str>> = ["b", "b_beta", "link", "link_beta"]
                .into_iter()
                .map(|k| (k, nodes.get(k).and_then(|v| v.as_str())))
                .collect();
            let want: BTreeMap<&str, Option<&str>> = [
                ("b", Some("b.py")),
                ("b_beta", Some("b.py")),
                ("link", Some("link.py")),
                ("link_beta", Some("link.py")),
            ]
            .into();
            assert_eq!(got, want, "reverse={reverse}");
            let edges = result["edges"].as_array().unwrap();
            assert!(
                edges.iter().any(|e| e["source"] == "app_main"
                    && e["target"] == "b_beta"
                    && e["relation"] == "calls"),
                "reverse={reverse}: {edges:?}"
            );
            assert!(
                edges
                    .iter()
                    .filter(|e| e["source_file"] == "app.py")
                    .all(|e| e["target"] != "link" && e["target"] != "link_beta"),
                "reverse={reverse}"
            );
        }
    }
}
