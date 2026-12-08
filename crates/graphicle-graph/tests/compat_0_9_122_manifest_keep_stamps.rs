// Adapted from Graphify 0.9.122 (2b951350), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_extract_cli.py
//! A no-op incremental `--no-cluster` run keeps the manifest's stamps
//! (#5531): an edit made after detection is not stamped as graph-backed,
//! while rows of files no longer scanned are still pruned.
use graphicle::detect::{ManifestOptions, load_manifest, save_manifest};
use serde_json::json;
use std::fs;

#[test]
fn keep_stamps_preserves_rows_and_still_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let keep = root.join("keep.py");
    let gone = root.join("x.py");
    fs::write(&keep, "def baseline():\n    return 1\n").unwrap();
    fs::write(&gone, "def x():\n    return 2\n").unwrap();
    let manifest = root.join("manifest.json");
    let k = keep.to_string_lossy().to_string();
    let g = gone.to_string_lossy().to_string();
    save_manifest(
        json!({"code": [k, g]}).as_object().unwrap(),
        &manifest,
        "both",
        &ManifestOptions {
            root: Some(root.clone()),
            scan_corpus: Some(vec![k.clone(), g.clone()]),
            ..Default::default()
        },
    )
    .unwrap();
    let before = load_manifest(&manifest, Some(&root));
    let row = |m: &serde_json::Value| {
        m.as_object()
            .unwrap()
            .iter()
            .find(|(key, _)| key.ends_with("keep.py"))
            .map(|(_, v)| v.clone())
    };
    let stamp = row(&before).unwrap();
    assert!(stamp["ast_hash"].as_str().is_some_and(|h| !h.is_empty()));
    // Edited after detection; x.py left the scan.
    fs::write(&keep, "def modified():\n    return 3\n").unwrap();
    save_manifest(
        json!({"code": [k.clone()]}).as_object().unwrap(),
        &manifest,
        "both",
        &ManifestOptions {
            root: Some(root.clone()),
            scan_corpus: Some(vec![k.clone()]),
            keep_stamps: true,
            ..Default::default()
        },
    )
    .unwrap();
    let after = load_manifest(&manifest, Some(&root));
    assert_eq!(row(&after).unwrap(), stamp);
    assert!(
        !after
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.ends_with("x.py"))
    );
    // A restamping save reads the edited bytes.
    save_manifest(
        json!({"code": [k.clone()]}).as_object().unwrap(),
        &manifest,
        "both",
        &ManifestOptions {
            root: Some(root.clone()),
            scan_corpus: Some(vec![k]),
            ..Default::default()
        },
    )
    .unwrap();
    let restamped = load_manifest(&manifest, Some(&root));
    assert_ne!(row(&restamped).unwrap()["ast_hash"], stamp["ast_hash"]);
}
