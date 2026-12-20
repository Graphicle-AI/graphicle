// Adapted from Graphify 0.9.130 (06dfcdc3, #5883), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_markdown_code_spans.py
//! A path-qualified mention (`Widget.cs::Widget`) resolves to the class
//! rather than tying with its same-named constructor; two colliding classes
//! still stay ambiguous.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (rel, text) in files {
        let p = root.join(rel);
        fs::write(&p, text).unwrap();
        paths.push(p);
    }
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn node(r: &Value, label: &str, source: &str) -> String {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["source_file"].as_str().unwrap_or("").contains(source))
        .unwrap_or_else(|| panic!("no node {label} in {source}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn references(r: &Value) -> BTreeSet<(String, String)> {
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_owned(),
                e["target"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn path_qualified_csharp_class_with_constructor_resolves_to_class() {
    let r = run(&[
        (
            "Widget.cs",
            "namespace Demo;\npublic class Widget\n{\n    private readonly int _size;\n    public Widget(int size) { _size = size; }\n    public int Render() => _size;\n}\n",
        ),
        (
            "SPEC.md",
            "## Classes\n\n- `Widget.cs::Widget` draws things.\n- `Widget.cs::Widget::Render` renders.\n- `Widget.cs::Widget::Widget` constructs.\n",
        ),
    ]);
    let classes = node(&r, "Classes", "SPEC.md");
    let refs = references(&r);
    for (label, what) in [
        ("Widget", "class"),
        (".Render()", "method"),
        (".Widget()", "constructor"),
    ] {
        let target = node(&r, label, "Widget.cs");
        assert!(
            refs.contains(&(classes.clone(), target)),
            "{what}: {refs:?}"
        );
    }
}

#[test]
fn path_qualified_csharp_duplicate_classes_remain_ambiguous() {
    let r = run(&[
        (
            "Dup.cs",
            "namespace A { public class Widget { public Widget() {} } }\nnamespace B { public class Widget { public Widget() {} } }\n",
        ),
        (
            "SPEC.md",
            "## Classes\n\n- `Dup.cs::Widget` is ambiguous.\n",
        ),
    ]);
    let classes = node(&r, "Classes", "SPEC.md");
    let targets: Vec<String> = references(&r)
        .into_iter()
        .filter(|(s, _)| *s == classes)
        .map(|(_, t)| t)
        .collect();
    assert!(targets.is_empty(), "{targets:?}");
}
