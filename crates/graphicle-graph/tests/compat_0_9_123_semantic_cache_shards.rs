// Adapted from Graphify 0.9.123 (c423a05f), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cache.py
//! Semantic cache entries live in a shard named by the first two hex
//! digits of their key (#1709); an older flat entry is still read, and a
//! newer shard entry wins over it.
use graphicle::cache::{CacheOptions, ExtractionCache};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        if p.is_dir() {
            json_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "json") {
            out.push(p);
        }
    }
}

#[test]
fn semantic_entries_are_sharded_and_flat_entries_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("doc.md");
    fs::write(&doc, "# Notes\nsome text\n").unwrap();
    let options = CacheOptions {
        root: root.clone(),
        kind: "semantic".into(),
        ..CacheOptions::default()
    };
    ExtractionCache::default()
        .save(
            &doc,
            &json!({"nodes": [{"id": "new", "source_file": "doc.md"}], "edges": []}),
            &options,
        )
        .unwrap();
    let mut files = vec![];
    json_files(&root, &mut files);
    let entries: Vec<&PathBuf> = files
        .iter()
        .filter(|p| p.components().any(|c| c.as_os_str() == "semantic"))
        .collect();
    assert_eq!(entries.len(), 1, "{files:?}");
    let entry = entries[0];
    let stem = entry.file_stem().unwrap().to_string_lossy().to_string();
    let shard = entry.parent().unwrap();
    assert_eq!(shard.file_name().unwrap().to_string_lossy(), &stem[..2]);
    let namespace = shard.parent().unwrap();
    // An older flat entry of the same key loses to the shard.
    let flat = namespace.join(format!("{stem}.json"));
    fs::write(
        &flat,
        fs::read_to_string(entry)
            .unwrap()
            .replace("\"new\"", "\"old\""),
    )
    .unwrap();
    let hit = ExtractionCache::default()
        .load(&doc, &options)
        .unwrap()
        .unwrap();
    assert_eq!(hit["nodes"][0]["id"], "new");
    // Without the shard the flat entry is read.
    fs::remove_file(entry).unwrap();
    let hit = ExtractionCache::default()
        .load(&doc, &options)
        .unwrap()
        .unwrap();
    assert_eq!(hit["nodes"][0]["id"], "old");
}
