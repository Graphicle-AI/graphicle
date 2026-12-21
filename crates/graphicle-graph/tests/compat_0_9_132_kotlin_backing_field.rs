// Adapted from Graphify 0.9.132 (b6a253ab, #6181), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_backing_field_recovery.py
//! A Kotlin 2.2 explicit backing field (`val count: Int` then
//! `field = 0`) no longer costs a file its symbols: the `field` keyword on
//! lines an ERROR region covers is blanked, kept only when the whole file
//! then parses cleanly.
mod compat132;
use compat132::*;
use graphicle::extract_languages::normalize_kotlin_explicit_backing_fields as normalize;

const BACKING_FIELD: &[u8] =
    b"package demo\n\nclass Counter {\n    val count: Int\n        field = 0\n\n    fun bump(): Int = 1\n}\n";
const SETTER_FIELD: &[u8] = b"package demo\n\nclass Box {\n    var value: Int = 0\n        set(v) {\n            field = v\n        }\n\n    fun read(): Int = value\n}\n";
const BROKEN: &[u8] = b"package demo\n\nclass Broken {\n    fun oops( {\n}\n";

#[test]
fn backing_field_file_parses_clean_after_rewrite() {
    let source = normalize(BACKING_FIELD).expect("the rewrite parses cleanly");
    assert_ne!(source, BACKING_FIELD);
    // Positions survive: same line count, and `field` is blanked in place.
    let count = |s: &[u8]| s.iter().filter(|b| **b == b'\n').count();
    assert_eq!(count(&source), count(BACKING_FIELD));
    let line = source.split(|b| *b == b'\n').nth(4).unwrap();
    assert!(!line.windows(5).any(|w| w == b"field"), "{line:?}");
    assert_eq!(source.len(), BACKING_FIELD.len());
}

#[test]
fn setter_field_is_left_untouched() {
    // `field = v` inside a custom setter parses; nothing is rewritten.
    assert_eq!(normalize(SETTER_FIELD), None);
}

#[test]
fn broken_file_without_backing_fields_is_left_untouched() {
    assert_eq!(normalize(BROKEN), None);
}

#[test]
fn extraction_recovers_symbols_after_a_backing_field() {
    let c = Corpus::new();
    let f = c.write("Counter.kt", std::str::from_utf8(BACKING_FIELD).unwrap());
    let result = c.extract(&[f]);
    let labels = all_labels(&result);
    assert!(
        labels.iter().any(|l| l == ".bump()"),
        "symbols after the backing field were lost: {labels:?}"
    );
    let file_node = node(&result, "Counter.kt");
    assert!(file_node.get("partial_extraction").is_none(), "{file_node}");
}
