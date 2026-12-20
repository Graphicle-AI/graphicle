// Adapted from Graphify 0.9.131 (92b0b36e, #6146), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_enum_members.py
//! A method called on an enum constant (`Status.OK.log()`, and chained
//! `Status.OK.builder().build()`) resolves across files; a name that is no
//! constant stays unresolved.
use graphicle::api::{ExtractOptions, extract};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

#[test]
fn enum_constant_method_and_chained_calls_resolve_across_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let builder = root.join("Builder.java");
    fs::write(
        &builder,
        "public class Builder { public void build() {} }\n",
    )
    .unwrap();
    let status = root.join("Status.java");
    fs::write(
        &status,
        "public enum Status {\n    OK, ERR;\n    public void log() {}\n    public Builder builder() { return new Builder(); }\n}\n",
    )
    .unwrap();
    let caller = root.join("Main.java");
    fs::write(
        &caller,
        "public class Main {\n    public void valid() { Status.OK.log(); }\n    public void missing() { Status.NOPE.log(); }\n    public void chained() { Status.OK.builder().build(); }\n}\n",
    )
    .unwrap();
    let r = extract(
        &[builder, status, caller],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let labels: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let calls: BTreeSet<(&str, &str)> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| {
            Some((
                *labels.get(e["source"].as_str()?)?,
                *labels.get(e["target"].as_str()?)?,
            ))
        })
        .collect();
    assert!(calls.contains(&(".valid()", ".log()")), "{calls:?}");
    assert!(!calls.contains(&(".missing()", ".log()")), "{calls:?}");
    assert!(calls.contains(&(".chained()", ".builder()")), "{calls:?}");
    assert!(calls.contains(&(".chained()", ".build()")), "{calls:?}");
}
