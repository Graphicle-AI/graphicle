// Adapted from Graphify 0.9.128 (b92216fb), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_go_blank_function_id.py
//! A blank Go `func _()` (stringer output) normalizes to the file's own
//! stem id; the file node keeps it and the function is salted apart.
use graphicle::api::{ExtractOptions, extract};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

#[test]
fn go_blank_function_keeps_file_node() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = [
        ("go.mod", "module example.com/m\n\ngo 1.22\n"),
        (
            "pkg/color/color.go",
            "package color\n\ntype Color int\n\nconst Red Color = 0\n",
        ),
        (
            "pkg/color/color_string.go",
            "package color\n\nfunc _() {\n\tvar x [1]struct{}\n\t_ = x[Red-0]\n}\n\nfunc _() {}\n\n\
             func (i Color) String() string { return \"\" }\n",
        ),
        (
            "main.go",
            "package main\n\nimport \"example.com/m/pkg/color\"\n\nfunc main() { _ = color.Red }\n",
        ),
    ];
    let mut paths = vec![];
    for (name, content) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        paths.push(path);
    }
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        ..Default::default()
    };
    let result = extract(&paths, &options).unwrap();
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in result["nodes"].as_array().unwrap() {
        by_id
            .entry(node["id"].as_str().unwrap_or("").to_string())
            .or_default()
            .push(node["label"].as_str().unwrap_or("").to_string());
    }
    assert_eq!(by_id["pkg_color_color_string"], vec!["color_string.go"]);
    let blank = by_id
        .iter()
        .filter(|(_, labels)| **labels == ["_()"])
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    assert_eq!(blank.len(), 1, "{by_id:?}");
    let contains = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "contains")
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect::<BTreeSet<_>>();
    assert!(contains.contains(&("pkg_color_color_string".to_string(), blank[0].clone())));
    assert!(contains.iter().all(|(s, t)| s != t));
}
