// Adapted from Graphify 0.9.124 (70a33c9a, #5625), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_language_overrides.py
//! Smarty templates (`.tpl`) are documents unless a language override
//! declares the extension as code.
use graphicle::detect::{FileType, classify_file};
use std::fs;

#[test]
fn smarty_templates_are_documents() {
    let dir = tempfile::tempdir().unwrap();
    let template = dir.path().join("page.tpl");
    fs::write(&template, "<h1>{$title}</h1>").unwrap();
    assert_eq!(classify_file(&template), Some(FileType::Document));
}
