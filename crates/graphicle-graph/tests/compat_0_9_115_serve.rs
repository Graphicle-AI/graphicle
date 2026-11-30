// Adapted from Graphify 0.9.115, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_extract.py
//! A JSON file over the size cap is skipped, not failed (#5131). The
//! exact-id path endpoint (#5361) is tested in `serve_find`.

#[test]
fn oversized_json_is_skipped_not_failed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.json");
    let mut text = String::from("{\"k\": \"");
    text.push_str(&"x".repeat(1024 * 1024 + 10));
    text.push_str("\"}");
    std::fs::write(&path, text).unwrap();
    let r = graphicle::extractors::json_config::extract_json(&path);
    assert!(r.get("error").is_none(), "{:?}", r.get("error"));
    assert!(r.get("skipped").is_some());
}
