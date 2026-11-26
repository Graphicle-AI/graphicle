// Adapted from Graphify 0.9.112 (c247c20e), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_delphi_form_resolution.py
//! A Delphi form (`Sample.dfm`) is linked to the unit that implements it
//! (`Sample.pas`) by base name (#5281): the form class references the unit
//! class, and each event handler stub the method of that name. Without the
//! unit nothing is invented.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::{Path, PathBuf};

const FORM: &str = "object SampleF: TSampleF\n  Caption = 'Sample'\n  OnShow = FormShow\n  object btnOk: TButton\n    Caption = 'OK'\n    OnClick = btnOkClick\n  end\nend\n";
const UNIT: &str = "unit Sample;\n\ninterface\n\ntype\n  TSampleF = class\n    procedure FormShow(Sender: TObject);\n    procedure btnOkClick(Sender: TObject);\n  end;\n\nimplementation\n\nprocedure TSampleF.FormShow(Sender: TObject);\nbegin\nend;\n\nprocedure TSampleF.btnOkClick(Sender: TObject);\nbegin\nend;\n\nend.\n";

fn write(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn run(with_unit: bool) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![write(&root, "Sample.dfm", FORM)];
    if with_unit {
        files.insert(0, write(&root, "Sample.pas", UNIT));
    }
    extract(
        &files,
        &ExtractOptions {
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap()
}

fn node<'a>(graph: &'a Value, label: &str, suffix: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["label"] == label
                && n["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with(suffix))
        })
        .unwrap_or_else(|| panic!("{label} in {suffix}"))
}

fn linked<'a>(graph: &'a Value, source: &Value, context: &str) -> Vec<&'a Value> {
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] == source["id"] && e["context"] == context)
        .collect()
}

fn target<'a>(graph: &'a Value, edge: &Value) -> &'a Value {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == edge["target"])
        .unwrap()
}

#[test]
fn form_without_its_unit_gets_no_invented_link() {
    let graph = run(false);
    assert!(
        !graph["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| { e["context"] == "event impl" || e["context"] == "form class" })
    );
}

#[test]
fn handlers_link_to_their_implementation() {
    let graph = run(true);
    for handler in ["btnOkClick()", "FormShow()"] {
        let stub = node(&graph, handler, "Sample.dfm");
        let edges = linked(&graph, stub, "event impl");
        assert_eq!(edges.len(), 1, "{handler}");
        let method = target(&graph, edges[0]);
        assert!(
            method["source_file"]
                .as_str()
                .unwrap()
                .ends_with("Sample.pas")
        );
        assert!(
            method["label"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains(&handler.to_lowercase()),
            "{method}"
        );
    }
}

#[test]
fn form_class_links_to_the_unit_class() {
    let graph = run(true);
    let class = node(&graph, "TSampleF", "Sample.dfm");
    let edges = linked(&graph, class, "form class");
    assert_eq!(edges.len(), 1);
    assert!(
        target(&graph, edges[0])["source_file"]
            .as_str()
            .unwrap()
            .ends_with("Sample.pas")
    );
}
