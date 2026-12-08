// Adapted from Graphify 0.9.122, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_markdown_ast_frontmatter_cache.py
//! A Markdown frontmatter edit refreshes the AST cache entry (frontmatter
//! affects page facts) but keeps the semantic one, which hashes the body
//! only (Graphify 0.9.122, 9c0e7f25, #5480).
use graphicle::api::{ExtractOptions, extract};
use graphicle::cache::{CacheOptions, ExtractionCache};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;

#[test]
fn markdown_frontmatter_edit_refreshes_ast_but_keeps_semantic_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let note = root.join("doc.md");
    for page in ["old", "new"] {
        fs::write(root.join(format!("{page}.md")), format!("# {page}\n")).unwrap();
    }
    let write = |target: &str| {
        fs::write(
            &note,
            format!("---\nconsulted: \"[[{target}]]\"\n---\n# Notes\n"),
        )
        .unwrap();
    };
    let assert_graph = |target: &str| {
        let result = extract(
            std::slice::from_ref(&note),
            &ExtractOptions {
                root: Some(root.clone()),
                cache_root: Some(root.clone()),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let metadata = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|n| n.get("frontmatter").filter(|f| !f.is_null()))
            .unwrap()
            .clone();
        assert_eq!(metadata["consulted"], format!("[[{target}]]"));
        let targets = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "references")
            .map(|e| e["target"].as_str().unwrap().to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(targets, BTreeSet::from([target.to_string()]));
    };
    write("old");
    assert_graph("old");
    let semantic_options = CacheOptions {
        root: root.clone(),
        kind: "semantic".into(),
        ..CacheOptions::default()
    };
    let semantic = json!({"nodes": [{"id": "meaning", "label": "Meaning", "source_file": "doc.md"}],
                          "edges": []});
    ExtractionCache::default()
        .save(&note, &semantic, &semantic_options)
        .unwrap();
    write("new");
    // Prime the body-only digest first to exercise the shared stat memo.
    let hit = ExtractionCache::default()
        .load(&note, &semantic_options)
        .unwrap()
        .expect("semantic hit");
    assert_eq!(hit["nodes"][0]["id"], "meaning");
    assert_graph("new");
    assert!(
        ExtractionCache::default()
            .load(&note, &semantic_options)
            .unwrap()
            .is_some()
    );
}
