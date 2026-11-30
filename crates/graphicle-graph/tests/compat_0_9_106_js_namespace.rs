// Adapted from Graphify 0.9.106 (075843e5, db21c4c6), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_js_namespace_import_call_edges.py
//! A JS/TS member call through a namespace import (`import * as m`) or a
//! whole-module require (`const m = require('./m')`, TS `import m =
//! require('./m')`) binds to the function the module exports under that
//! name (#5114), never to an exported object (#5144), and not when a
//! parameter or local rebinds the receiver.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        graphicle::rcfile::set_language_overrides(None);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root.join(rel);
        std::fs::write(&path, text).unwrap();
        path
    }
    fn run(&self, paths: &[PathBuf]) -> Value {
        extract(
            paths,
            &ExtractOptions {
                root: Some(self.root.clone()),
                cache_root: Some(self.root.join("cache")),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap()
    }
}

/// `(source label, target label, target file name)` of every calls edge
/// from `go()` to a node labelled `target`.
fn hits(graph: &Value, target: &str) -> Vec<(String, String, String)> {
    let nodes = graph["nodes"].as_array().unwrap();
    let by_id = |id: &Value| nodes.iter().find(|n| n["id"] == *id);
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| Some((by_id(&e["source"])?, by_id(&e["target"])?)))
        .filter(|(s, t)| s["label"] == "go()" && t["label"] == target)
        .map(|(s, t)| {
            let file = Path::new(t["source_file"].as_str().unwrap_or(""))
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                s["label"].as_str().unwrap().to_string(),
                t["label"].as_str().unwrap().to_string(),
                file,
            )
        })
        .collect()
}

#[test]
fn namespace_import_and_whole_module_require_call_edges() {
    let cases = [
        (
            ".js",
            "function format(x) { return x; }\nmodule.exports = { format };\n",
            "const helpers = require('./helpers');\nfunction go(x) { return helpers.format(x); }\n",
        ),
        (
            ".js",
            "function format(x) { return x; }\nmodule.exports = { format };\n",
            "const { format } = require('./helpers');\nfunction go(x) { return format(x); }\n",
        ),
        (
            ".js",
            "export function format(x) { return x; }\n",
            "import * as helpers from './helpers.js';\nexport function go(x) { return helpers.format(x); }\n",
        ),
        (
            ".js",
            "export function format(x) { return x; }\n",
            "import { format } from './helpers.js';\nexport function go(x) { return format(x); }\n",
        ),
        (
            ".ts",
            "export function format(x: string) { return x; }\n",
            "import * as helpers from './helpers';\nexport function go(x: string) { return helpers.format(x); }\n",
        ),
        (
            ".ts",
            "export function format(x: string) { return x; }\n",
            "import { format } from './helpers';\nexport function go(x: string) { return format(x); }\n",
        ),
        (
            ".ts",
            "export function format(x: string) { return x; }\n",
            "import helpers = require('./helpers');\nexport function go(x: string) { return helpers.format(x); }\n",
        ),
    ];
    for (ext, module, consumer) in cases {
        let f = Fixture::new();
        let helper = f.write(&format!("helpers{ext}"), module);
        let user = f.write(&format!("user{ext}"), consumer);
        let graph = f.run(&[helper, user]);
        assert_eq!(
            hits(&graph, "format()"),
            vec![(
                "go()".to_string(),
                "format()".to_string(),
                format!("helpers{ext}")
            )],
            "{consumer}"
        );
    }
}

#[test]
fn namespace_receiver_shadowed_has_no_call_edge() {
    for consumer in [
        "const helpers = require('./helpers');\nfunction go(helpers) { return helpers.format(); }\n",
        "const helpers = require('./helpers');\nfunction go() { const helpers = {}; return helpers.format(); }\n",
        "import * as helpers from './helpers.js';\nexport function go(helpers) { return helpers.format(); }\n",
        "import * as helpers from './helpers.js';\nexport function go() { const helpers = {}; return helpers.format(); }\n",
    ] {
        let f = Fixture::new();
        let helper = f.write(
            "helpers.js",
            "export function format() {}\nmodule.exports = { format };\n",
        );
        let user = f.write("user.js", consumer);
        let graph = f.run(&[helper, user]);
        assert!(hits(&graph, "format()").is_empty(), "{consumer}");
    }
}

#[test]
fn namespace_member_call_to_non_callable_export_has_no_call_edge() {
    for (module, consumer) in [
        (
            "const handler = { a: 1 };\nmodule.exports = { handler };\n",
            "const m = require('./helpers');\nfunction go() { return m.handler(); }\n",
        ),
        (
            "export const handler = { a: 1 };\n",
            "import * as m from './helpers.js';\nexport function go() { return m.handler(); }\n",
        ),
    ] {
        let f = Fixture::new();
        let helper = f.write("helpers.js", module);
        let user = f.write("user.js", consumer);
        let graph = f.run(&[helper, user]);
        assert!(hits(&graph, "handler").is_empty(), "{consumer}");
    }
}

#[test]
fn namespace_member_call_to_callable_export_is_unaffected() {
    let f = Fixture::new();
    let helper = f.write(
        "helpers.js",
        "function handler() { return 1; }\nmodule.exports = { handler };\n",
    );
    let user = f.write(
        "user.js",
        "const m = require('./helpers');\nfunction go() { return m.handler(); }\n",
    );
    let graph = f.run(&[helper, user]);
    assert_eq!(hits(&graph, "handler()").len(), 1);
}
