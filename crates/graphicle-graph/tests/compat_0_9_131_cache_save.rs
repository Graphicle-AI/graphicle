// Adapted from Graphify 0.9.131 (49580669, #6097), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_cache.py
//! Saving a cache entry makes its folder for every kind and writes the whole
//! payload: an AST entry under a cache root that does not exist yet, and a
//! multi-megabyte entry, both read back intact. (Upstream's double-close
//! test patches os.close; Rust closes the temporary file once by ownership.)
use graphicle::cache::{CacheOptions, ExtractionCache};
use serde_json::json;
use std::fs;

#[test]
fn save_non_semantic_kind_creates_missing_target_dir() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let src = root.join("bar.py");
    fs::write(&src, "def y(): pass\n").unwrap();
    let options = CacheOptions {
        root: root.clone(),
        kind: "ast".into(),
        cache_root: Some(root.join("custom_cache")),
        ..CacheOptions::default()
    };
    ExtractionCache::default()
        .save(
            &src,
            &json!({"nodes": [{"id": "n1"}], "edges": []}),
            &options,
        )
        .unwrap();
    let loaded = ExtractionCache::default()
        .load(&src, &options)
        .unwrap()
        .unwrap();
    assert_eq!(loaded["nodes"][0]["id"], "n1");
}

#[test]
fn save_large_payload_round_trip_integrity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let src = root.join("large.py");
    fs::write(&src, "x = 1\n").unwrap();
    let large = "x".repeat(2 * 1024 * 1024);
    let payload = json!({
        "nodes": (0..5).map(|i| json!({"id": format!("n{i}"), "label": large})).collect::<Vec<_>>(),
        "edges": (0..4).map(|i| json!({"source": format!("n{i}"), "target": format!("n{}", i + 1), "data": large})).collect::<Vec<_>>(),
    });
    let options = CacheOptions {
        root: root.clone(),
        kind: "ast".into(),
        ..CacheOptions::default()
    };
    ExtractionCache::default()
        .save(&src, &payload, &options)
        .unwrap();
    let loaded = ExtractionCache::default()
        .load(&src, &options)
        .unwrap()
        .unwrap();
    assert_eq!(loaded["nodes"], payload["nodes"]);
    assert_eq!(loaded["edges"], payload["edges"]);
}
