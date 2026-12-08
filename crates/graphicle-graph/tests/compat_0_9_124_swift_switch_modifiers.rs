// Adapted from Graphify 0.9.124 (85615618, #5641), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_swift_switch_modifier_idents.py
//! A local named like a contextual modifier (`prefix`, `open`, ...) used as
//! a value after `return` in a Swift `switch` case broke the parse (#5006);
//! such identifiers are parenthesized when that makes the file parse
//! cleanly, and only then.
use graphicle::extract_languages::{extract_language, swift_switch_modifier_ranges};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;

const MODIFIER_IDENTS: &[&str] = &[
    "prefix",
    "postfix",
    "infix",
    "open",
    "final",
    "required",
    "convenience",
    "weak",
    "unowned",
    "mutating",
    "nonmutating",
    "public",
    "private",
    "internal",
    "fileprivate",
    "distributed",
    "override",
    "optional",
    "dynamic",
    "nonisolated",
];

fn extract_one(source: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("code.swift");
    fs::write(&path, source).unwrap();
    extract_language(&path, "swift")
}

fn labels(result: &Value) -> Vec<String> {
    result["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["label"].as_str().map(str::to_string))
        .collect()
}

fn raw_callees(result: &Value) -> BTreeSet<String> {
    result["raw_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["callee"].as_str().map(str::to_string))
        .collect()
}

fn no_parse_errors(result: &Value) -> bool {
    result.get("parse_errors").is_none_or(Value::is_null)
}

fn switch_source(ident: &str, case_body: &str) -> String {
    format!(
        "let {ident} = \"x\"\n\
         func f(kind: Int) -> String {{\n\
         \x20   switch kind {{\n\
         \x20   case 0:\n\
         \x20       {case_body}\n\
         \x20   default:\n\
         \x20       return \"z\"\n\
         \x20   }}\n\
         }}\n\
         func later() -> Int {{ return 2 }}\n"
    )
}

fn assert_clean(result: &Value, context: &str) {
    assert!(
        no_parse_errors(result),
        "{context}: {}",
        result["parse_errors"]
    );
    let labels = labels(result);
    assert!(labels.contains(&"f()".to_string()), "{context}: {labels:?}");
    assert!(
        labels.contains(&"later()".to_string()),
        "{context}: {labels:?}"
    );
    // The broken parse reads `switch kind { ... }` as a call to `kind`.
    assert!(!raw_callees(result).contains("kind"), "{context}");
}

#[test]
fn return_modifier_plus_string_has_no_parse_error() {
    for ident in MODIFIER_IDENTS {
        let result = extract_one(&switch_source(ident, &format!("return {ident} + \"a\"")));
        assert_clean(&result, ident);
    }
}

#[test]
fn return_modifier_member_access_has_no_parse_error() {
    for ident in MODIFIER_IDENTS {
        let result = extract_one(&switch_source(
            ident,
            &format!("return {ident}.count > 0 ? \"a\" : \"b\""),
        ));
        assert_clean(&result, ident);
    }
}

#[test]
fn bare_return_prefix_already_parses() {
    let result = extract_one(&switch_source("prefix", "return prefix"));
    assert!(no_parse_errors(&result));
    assert!(labels(&result).contains(&"f()".to_string()));
    assert!(!raw_callees(&result).contains("kind"));
}

#[test]
fn if_body_already_parses() {
    let result = extract_one(
        "let prefix = \"x\"\nfunc f(kind: Int) -> String {\n    if kind == 0 {\n        return prefix + \"a\"\n    }\n    return \"z\"\n}\n",
    );
    assert!(no_parse_errors(&result));
    assert!(labels(&result).contains(&"f()".to_string()));
}

#[test]
fn real_prefix_operator_declaration_is_untouched() {
    let result = extract_one(
        "\nprefix func %% (x: Int) -> Int { x }\nopen class Base {}\nfinal class Item: Base {\n    public func plus(_ x: Int) -> Int { x }\n    override func plus(_ x: Int, _ y: Int) -> Int { x + y }\n}\nfunc f(kind: Int) -> Int {\n    switch kind {\n    case 0:\n        return %%(1)\n    default:\n        return 0\n    }\n}\n",
    );
    assert!(no_parse_errors(&result), "{}", result["parse_errors"]);
    let labels = labels(&result);
    for label in ["Base", "Item", ".plus()", "f()"] {
        assert!(labels.contains(&label.to_string()), "{label}: {labels:?}");
    }
}

#[test]
fn rewrite_is_refused_when_another_syntax_error_remains() {
    let result = extract_one(
        "let prefix = \"x\"\nfunc f(kind: Int) -> String {\n    switch kind {\n    case 0:\n        return prefix + \"a\"\n    default:\n        return \"z\"\n    }\n    this is not valid swift @@@\n}\n",
    );
    assert!(!no_parse_errors(&result));
}

#[test]
fn non_switch_parse_error_with_modifier_ident_is_not_rewritten() {
    let result = extract_one(
        "let prefix = \"x\"\nfunc f() {\n    foo(\n        return prefix + \"a\"\n    )\n}\n",
    );
    assert!(!no_parse_errors(&result));
}

#[test]
fn ranges_ignore_modifier_outside_switch_when_file_also_has_switch() {
    let source = "let prefix = \"x\"\nfunc f(kind: Int) -> String {\n    switch kind {\n    case 0:\n        return prefix + \"a\"\n    default:\n        return \"z\"\n    }\n}\nfunc g() {\n    foo(\n        return prefix + \"a\"\n    )\n}\n";
    let raw = source.as_bytes();
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_swift::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(raw, None).unwrap();
    let spans = swift_switch_modifier_ranges(tree.root_node(), raw);
    let texts: Vec<&str> = spans
        .iter()
        .map(|(s, e)| std::str::from_utf8(&raw[*s..*e]).unwrap())
        .collect();
    assert_eq!(texts, vec!["prefix"]);
    let needle = "return prefix + \"a\"";
    let switch_prefix = source.find(needle).unwrap();
    let non_switch_prefix = source[switch_prefix + 1..].find(needle).unwrap() + switch_prefix + 1;
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].0, switch_prefix + "return ".len());
    assert!(!(spans[0].0 <= non_switch_prefix && non_switch_prefix < spans[0].1));
}
