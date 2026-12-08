// Adapted from Graphify 0.9.124 (95855ee1, #3217), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_languages.py
//! Apex methods whose return type has a dot or a generic with a comma are
//! extracted; a generic local with an initializer and control flow lines
//! are still no methods.
use graphicle::extractors::apex::extract_apex;
use std::collections::BTreeSet;
use std::fs;

fn labels(name: &str, source: &str) -> BTreeSet<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, source).unwrap();
    extract_apex(&path).unwrap()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["label"].as_str().unwrap().to_string())
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn apex_method_return_type_with_comma_dot_or_nesting_is_not_dropped() {
    let got = labels(
        "Repro.cls",
        "public with sharing class Repro {\n\
         \x20   public static String simpleReturn() { return ''; }\n\
         \x20   public static Map<String, Object> commaGeneric() { return null; }\n\
         \x20   public Database.QueryLocator dottedReturn(Database.BatchableContext bc) { return null; }\n\
         \x20   private static List<Map<String, Id>> nestedGeneric() { return null; }\n\
         }\n",
    );
    assert_eq!(
        got,
        set(&[
            "Repro.cls",
            "Repro",
            ".simpleReturn()",
            ".commaGeneric()",
            ".dottedReturn()",
            ".nestedGeneric()",
        ])
    );
}

#[test]
fn apex_method_return_type_fix_does_not_match_initializers_or_control_flow() {
    let got = labels(
        "Repro2.cls",
        "public with sharing class Repro2 {\n\
         \x20   public void run() {\n\
         \x20       Map<Id, Repro2> m = new Map<Id, Repro2>();\n\
         \x20       if (m != null) {\n\
         \x20           for (Id k : m.keySet()) {\n\
         \x20               System.debug(k);\n\
         \x20           }\n\
         \x20       }\n\
         \x20       List<String> names = new List<String>();\n\
         \x20   }\n\
         \x20   public static Map<String, List<Object>> deepGeneric() { return null; }\n\
         }\n",
    );
    assert_eq!(
        got,
        set(&["Repro2.cls", "Repro2", ".run()", ".deepGeneric()"])
    );
}
