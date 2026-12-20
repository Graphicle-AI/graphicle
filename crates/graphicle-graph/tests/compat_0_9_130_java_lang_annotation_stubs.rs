// Adapted from Graphify 0.9.130 (9ed9d945, #5970), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_lang_annotation_stubs.py
//! `java.lang` annotations (`@Override`, `@Deprecated`, ...) leave no
//! sourceless stub; a project annotation of the same name (declared in the
//! file, its package, or imported) keeps its edge.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const NOISE: [&str; 6] = [
    "Override",
    "Deprecated",
    "SuppressWarnings",
    "FunctionalInterface",
    "SafeVarargs",
    "java.lang.Override",
];

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (name, body) in files {
        let p = root.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            ..Default::default()
        },
    )
    .unwrap()
}

/// Method label -> {(target label, target source file)} over attribute edges.
fn attribute_targets(r: &Value) -> BTreeMap<String, BTreeSet<(String, String)>> {
    let nodes: BTreeMap<&str, &Value> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap_or(""), n))
        .collect();
    let mut out: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for e in r["edges"].as_array().unwrap() {
        if e["relation"] == "references" && e["context"] == "attribute" {
            let src = nodes[e["source"].as_str().unwrap()]["label"]
                .as_str()
                .unwrap_or("")
                .trim_matches(|c| c == '.' || c == '(' || c == ')')
                .to_string();
            let t = e["target"].as_str().unwrap_or("");
            let (label, file) = match nodes.get(t) {
                Some(n) => (
                    n["label"].as_str().unwrap_or("").to_string(),
                    n["source_file"].as_str().unwrap_or("").to_string(),
                ),
                None => (t.to_string(), String::new()),
            };
            out.entry(src).or_default().insert((label, file));
        }
    }
    out
}

fn pair(label: &str, file: &str) -> (String, String) {
    (label.into(), file.into())
}

#[test]
fn java_lang_annotations_leave_no_stub() {
    let r = run(&[(
        "src/demo/Impl.java",
        "package demo;\n@interface Audited {}\n@Deprecated\n@SuppressWarnings(\"unchecked\")\nclass Impl extends Base {\n    @Override\n    public String name() { return \"x\"; }\n    @java.lang.Override @SafeVarargs @Audited\n    final void all(String... xs) {}\n    @org.junit.Test\n    void check() {}\n}\n@FunctionalInterface\ninterface Fn { void run(); }\n",
    )]);
    let stub_labels: BTreeSet<&str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["source_file"].as_str().is_none_or(str::is_empty))
        .filter_map(|n| n["label"].as_str())
        .collect();
    assert!(
        NOISE.iter().all(|n| !stub_labels.contains(n)),
        "{stub_labels:?}"
    );
    let targets = attribute_targets(&r);
    assert!(
        targets
            .values()
            .flatten()
            .all(|(label, _)| !NOISE.contains(&label.as_str())),
        "{targets:?}"
    );
    assert!(
        targets["all"].contains(&pair("Audited", "src/demo/Impl.java")),
        "{targets:?}"
    );
    assert!(
        targets["check"]
            .iter()
            .any(|(label, _)| label.contains("Test")),
        "{targets:?}"
    );
}

/// A same-package declaration, an explicit import and a declaration in the
/// file itself all shadow `java.lang`.
#[test]
fn project_annotations_named_like_java_lang_keep_their_edge() {
    let r = run(&[
        (
            "src/other/Deprecated.java",
            "package other;\npublic @interface Deprecated {}\n",
        ),
        (
            "src/demo/Override.java",
            "package demo;\npublic @interface Override {}\n",
        ),
        (
            "src/demo/Use.java",
            "package demo;\nimport other.Deprecated;\n@interface SuppressWarnings {}\nclass Use {\n    @Override void a() {}\n    @Deprecated void b() {}\n    @SuppressWarnings void c() {}\n    @FunctionalInterface void d() {}\n}\n",
        ),
    ]);
    let targets = attribute_targets(&r);
    assert_eq!(
        targets["a"],
        BTreeSet::from([pair("Override", "src/demo/Override.java")])
    );
    assert_eq!(
        targets["b"],
        BTreeSet::from([pair("Deprecated", "src/other/Deprecated.java")])
    );
    assert_eq!(
        targets["c"],
        BTreeSet::from([pair("SuppressWarnings", "src/demo/Use.java")])
    );
    // No project `FunctionalInterface`: that one is java.lang's, so no edge.
    assert!(!targets.contains_key("d"), "{targets:?}");
}
