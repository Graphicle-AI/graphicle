// Adapted from Graphify 0.9.118, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_csharp_contextual_names.py, tests/test_objc_extractor.py,
// tests/test_c_extractor.py, tests/test_svelte_imports.py
//! Extraction changes ported from Graphify 0.9.118: C# contextual keywords
//! used as names (#5043), Objective-C `-setup`/`-_setup` twins, C struct
//! callback calls, and Svelte imports through export-star barrels (#5399).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(dir.path().join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn labels(r: &Value) -> Vec<String> {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["label"].as_str().map(str::to_string))
        .collect()
}

fn calls(r: &Value) -> Vec<(String, String)> {
    let nodes = r["nodes"].as_array().unwrap();
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .unwrap_or("")
            .to_string()
    };
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect()
}

const CASCADE: &str = "namespace Repro\n{\n    public sealed class Tilt\n    {\n        public bool Check(bool direction, bool full, Vector2 v)\n        {\n            bool partial = false;\n            if (direction)\n            {\n                partial |= v != Vector2.zero && !full;\n            }\n            else\n            {\n                full = v == Vector2.zero;\n            }\n            return After(partial, full);\n        }\n\n        private static bool After(bool partway, bool full)\n        {\n            return partway && !full;\n        }\n    }\n}\n";

#[test]
fn csharp_contextual_keyword_name_keeps_the_rest_of_the_file() {
    let r = run(&[("Tilt.cs", CASCADE)]);
    let labels = labels(&r);
    for label in ["Tilt", ".Check()", ".After()"] {
        assert!(labels.iter().any(|l| l == label), "{label}: {labels:?}");
    }
    assert!(calls(&r).contains(&(".Check()".into(), ".After()".into())));
    let after = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == ".After()")
        .unwrap();
    // The rewrite keeps every line in place.
    assert_eq!(after["source_location"], "L19");
}

#[test]
fn escape_is_byte_length_preserving_and_only_for_failing_files() {
    let escaped =
        graphicle::extract_languages::escape_csharp_contextual_names(CASCADE.as_bytes()).unwrap();
    assert_eq!(escaped.len(), CASCADE.len());
    assert!(String::from_utf8(escaped).unwrap().contains("@partial"));
    assert!(
        graphicle::extract_languages::escape_csharp_contextual_names(
            b"class A { void M() { var x = 1; } }\n"
        )
        .is_none()
    );
}

#[test]
fn objc_underscore_method_twins_keep_their_own_nodes() {
    let r = run(&[(
        "Thing.m",
        "@interface Thing : NSObject\n- (void)setup;\n- (void)_setup;\n@end\n@implementation Thing\n- (void)setup { [self _setup]; }\n- (void)_setup { }\n@end\n",
    )]);
    let nodes = r["nodes"].as_array().unwrap();
    let ids = |label: &str| {
        nodes
            .iter()
            .filter(|n| n["label"] == label)
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (public, private) = (ids("-setup"), ids("-_setup"));
    assert_eq!((public.len(), private.len()), (1, 1), "{nodes:?}");
    assert!(public.is_disjoint(&private));
}

#[test]
fn c_struct_callback_call_binds_no_free_function() {
    let r = run(&[(
        "cb.c",
        "struct ops { void (*run)(void); };\nvoid run(void) {}\nvoid go(struct ops *o) { o->run(); }\n",
    )]);
    assert!(
        !calls(&r).contains(&("go()".into(), "run()".into())),
        "{:?}",
        calls(&r)
    );
}

#[test]
fn svelte_import_through_an_export_star_barrel() {
    let r = run(&[
        ("lib/util.ts", "export function helper() { return 1; }\n"),
        ("lib/index.ts", "export * from './util';\n"),
        (
            "App.svelte",
            "<script lang=\"ts\">\nimport { helper } from './lib';\nconst x = helper();\n</script>\n<p>{x}</p>\n",
        ),
    ]);
    let nodes = r["nodes"].as_array().unwrap();
    let helper = nodes.iter().find(|n| n["label"] == "helper()").unwrap()["id"].clone();
    let reached = r["edges"].as_array().unwrap().iter().any(|e| {
        e["target"] == helper
            && e["source_file"]
                .as_str()
                .is_some_and(|f| f.ends_with("App.svelte"))
    });
    assert!(reached, "{:?}", r["edges"]);
}

/// Graphify 0.9.109: Swift `_flatMap` / `flatMap` of one type (with its
/// extension) keep their own nodes; C# files are decoded before the parse
/// (#5194).
#[test]
fn swift_method_twins_keep_their_own_nodes() {
    let r = run(&[(
        "Box.swift",
        "class Box {\n    func flatMap() {}\n}\nextension Box {\n    func _flatMap() { flatMap() }\n}\n",
    )]);
    let ids = |label: &str| {
        r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["label"] == label)
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let (public, private) = (ids(".flatMap()"), ids("._flatMap()"));
    assert_eq!((public.len(), private.len()), (1, 1), "{:?}", r["nodes"]);
    assert_ne!(public, private);
}

/// Graphify 0.9.109 (#5193): an explicit interface implementation
/// (`int IA.Get()`) gets its own salted node, is no call target by name,
/// and leaves the ordinary `Get()` on the plain id.
#[test]
fn csharp_explicit_interface_implementation_is_kept_apart() {
    let r = run(&[(
        "Svc.cs",
        "interface IA { int Get(); }\nclass Svc : IA {\n    int IA.Get() { return 1; }\n    public int Get() { return 2; }\n    public int Use() { return Get(); }\n}\n",
    )]);
    let nodes = r["nodes"].as_array().unwrap();
    let gets = nodes
        .iter()
        .filter(|n| n["label"] == ".Get()" && n["id"].as_str().unwrap().starts_with("svc_svc_"))
        .collect::<Vec<_>>();
    assert_eq!(gets.len(), 2, "{nodes:?}");
    let explicit = gets
        .iter()
        .find(|n| n["metadata"]["explicit_interface"] == "IA")
        .expect("explicit node");
    let plain = gets
        .iter()
        .find(|n| n["metadata"]["explicit_interface"].is_null())
        .unwrap();
    assert!(explicit["id"].as_str().unwrap().len() > plain["id"].as_str().unwrap().len());
    assert!(
        calls(&r)
            .iter()
            .any(|(s, t)| s == ".Use()" && t == ".Get()")
    );
    let explicit_id = explicit["id"].clone();
    assert!(
        !r["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["relation"] == "calls" && e["target"] == explicit_id)
    );
}
