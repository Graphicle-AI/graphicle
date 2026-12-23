//! `new List<int>()` never constructs an enum member named `List`, whether
//! the enum's file is part of the update or not.
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn cli(args: &[&str]) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{args:?}: {}{}", out.stdout, out.stderr);
}

/// Every node as (id, label, file) and edge as (source, target, relation).
type Shape = (BTreeSet<[String; 3]>, BTreeSet<[String; 3]>);

fn shape(root: &Path) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let rows = |list: &Value, keys: [&str; 3]| {
        list.as_array()
            .unwrap()
            .iter()
            .map(|v| keys.map(|k| v[k].as_str().unwrap_or("").to_string()))
            .collect()
    };
    (
        rows(&graph["nodes"], ["id", "label", "source_file"]),
        rows(&graph["links"], ["source", "target", "relation"]),
    )
}

/// The graph after `edited` changes in an indexed project, and the graph of
/// the same files built afresh.
fn updated_and_fresh(files: &[(&str, &str)], edited: &str) -> [Shape; 2] {
    let run = |update: bool| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let write = |suffix: &str| {
            for (name, text) in files {
                let path = root.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let end = if *name == edited { suffix } else { "" };
                fs::write(path, format!("{text}{end}")).unwrap();
            }
        };
        let path = root.to_str().unwrap();
        if update {
            write("");
            cli(&["update", path]);
        }
        write("// edited\n");
        cli(&["update", path]);
        shape(&root)
    };
    [run(true), run(false)]
}

#[test]
fn an_update_binds_no_construction_to_an_unchanged_enum_member() {
    let [updated, fresh] = updated_and_fresh(
        &[
            (
                "Lib/Kinds.cs",
                "namespace Demo\n{\n    public enum ViewKind { List, Grid }\n}\n",
            ),
            (
                "App/Factory.cs",
                "using System.Collections.Generic;\n\nnamespace Demo\n{\n    public class Factory\n    {\n        public List<int> Items;\n        public object MakeList() { return new List<int>(); }\n    }\n}\n",
            ),
        ],
        "App/Factory.cs",
    );
    let to_member = |edges: &BTreeSet<[String; 3]>| {
        edges
            .iter()
            .filter(|[_, target, relation]| {
                relation == "calls" && target.ends_with("viewkind_list")
            })
            .count()
    };
    assert_eq!(to_member(&fresh.1), 0, "{:?}", fresh.1);
    assert_eq!(to_member(&updated.1), 0, "{:?}", updated.1);
}
