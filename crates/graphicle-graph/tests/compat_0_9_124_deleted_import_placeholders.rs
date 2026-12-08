// Adapted from Graphify 0.9.124 (8642931c, #5638), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_watch.py
//! An update after a deleted file re-extracts the unchanged files that
//! import, re-export or include it, so they keep the unresolved
//! placeholder a full build gives them.
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn update(root: &Path) {
    let args = vec!["update".to_string(), root.to_string_lossy().to_string()];
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(root: &Path) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    let edges = graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    (nodes, edges)
}

/// (files, deleted file).
type Case<'a> = (Vec<(&'a str, &'a str)>, &'a str);

#[test]
fn incremental_update_keeps_unresolved_placeholder_after_delete() {
    let cases: [Case; 4] = [
        (
            vec![
                ("a.py", "def f():\n    return 1\n"),
                ("b.py", "from a import f\n\ndef g():\n    return f()\n"),
            ],
            "a.py",
        ),
        (
            vec![
                ("lib/x.ts", "export function x() { return 1; }\n"),
                ("lib/index.ts", "export * from \"./x\";\n"),
                (
                    "app.ts",
                    "import { x } from \"./lib\";\nexport function run() { return x(); }\n",
                ),
            ],
            "lib/x.ts",
        ),
        (
            vec![
                ("foo.h", "int foo(void);\n"),
                (
                    "main.c",
                    "#include \"foo.h\"\nint main(void) { return 0; }\n",
                ),
            ],
            "foo.h",
        ),
        (
            vec![
                ("views/partials/header.ejs", "<header>Site</header>\n"),
                (
                    "views/index.ejs",
                    "<%- include('partials/header') %>\n<h1>Home</h1>\n",
                ),
            ],
            "views/partials/header.ejs",
        ),
    ];
    for (files, deleted) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (rel, text) in &files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        update(&root);
        fs::remove_file(root.join(deleted)).unwrap();
        update(&root);
        let incremental = shape(&root);
        fs::remove_dir_all(root.join(".graphicle")).unwrap();
        update(&root);
        let full = shape(&root);
        assert_eq!(incremental.0, full.0, "{deleted}: nodes");
        assert_eq!(incremental.1, full.1, "{deleted}: edges");
    }
}
