// Adapted from Graphify 0.9.131 (648069f5, #6116), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_objc_enumerator_attributes.py
//! An `__attribute__` on an Objective-C enumerator that has an explicit
//! value no longer drops the whole `NS_ENUM` body; an invalid body still
//! fails closed.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn run(body: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("Mode.h");
    std::fs::write(&path, body).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(cache.path().to_path_buf()),
        parallel: false,
        ..Default::default()
    };
    let first = extract(std::slice::from_ref(&path), &options).unwrap();
    let again = extract(std::slice::from_ref(&path), &options).unwrap();
    assert_eq!(edges(&first), edges(&again));
    first
}

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

#[test]
fn deprecated_enumerator_with_value_keeps_member_locations() {
    let result = run("@protocol Observer
@end
typedef NS_ENUM(int, Mode) {
    Old __attribute__((deprecated(\"legacy\"))) = 1,
    Other __attribute__((deprecated(
        \"use Current\"))) = 2,
    Current = 3,
};
");
    let nodes: BTreeMap<&str, &Value> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let cases: BTreeSet<(String, String)> = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "case_of" && nodes[e["source"].as_str().unwrap()]["label"] == "Mode"
        })
        .map(|e| {
            let target = nodes[e["target"].as_str().unwrap()];
            (
                target["label"].as_str().unwrap().to_string(),
                target["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        cases,
        BTreeSet::from([
            ("Old".into(), "L4".into()),
            ("Other".into(), "L5".into()),
            ("Current".into(), "L7".into()),
        ])
    );
}

#[test]
fn attribute_does_not_mask_invalid_enum_body() {
    for invalid in ["Broken = ,", "Broken Next,"] {
        let result = run(&format!(
            "@protocol Observer
@end
typedef NS_ENUM(int, Mode) {{
    Old __attribute__((deprecated(\"legacy\"))) = 1,
    {invalid}
}};
"
        ));
        assert!(
            !edges(&result).iter().any(|e| e["relation"] == "case_of"),
            "{invalid}"
        );
    }
}
