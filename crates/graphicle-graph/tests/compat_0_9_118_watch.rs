// Adapted from Graphify 0.9.118 (57f16235), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_update_restore_report.py
//! A clustered update whose GRAPH_REPORT.md is missing goes on past the
//! unchanged gates and restores it, leaving an equivalent graph.json in
//! place (#4740).
use graphicle::watch::{self, RebuildOptions};
use std::fs;

#[test]
fn update_restores_a_missing_clustered_report() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("a.py"),
        "def a():\n    return b()\n\ndef b():\n    return 1\n",
    )
    .unwrap();
    let options = RebuildOptions {
        acquire_lock: false,
        ..Default::default()
    };
    let first = watch::rebuild(dir.path(), &options).unwrap();
    assert!(first.success, "{:?}", first.messages);
    let out = dir.path().join(".graphicle");
    let report = out.join("GRAPH_REPORT.md");
    assert!(report.is_file());
    let graph_before = fs::read(out.join("graph.json")).unwrap();
    fs::remove_file(&report).unwrap();
    let second = watch::rebuild(dir.path(), &options).unwrap();
    assert!(second.success, "{:?}", second.messages);
    assert!(report.is_file(), "{:?}", second.messages);
    assert_eq!(fs::read(out.join("graph.json")).unwrap(), graph_before);
}
