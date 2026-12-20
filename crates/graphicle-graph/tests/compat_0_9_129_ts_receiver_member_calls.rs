// Adapted from Graphify 0.9.129 (c1ee0ec7, #5928; 1cfc9467, #5889),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_ts_receiver_member_calls.py
//! A JS/TS `Type.method()` resolves with no type table in the corpus
//! (plain JavaScript included), unless a parameter, local or module value
//! hides the class; a receiver assigned from a static factory call
//! (`const s = Svc.create()`) is typed by the factory's return.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const LOCAL_REPO: &str =
    "export class Repo {\n  save(): void {}\n  static staticSave(): void {}\n}\n";

type Calls = BTreeSet<(String, String)>;

fn calls(files: &[(&str, &str)]) -> (Calls, Value) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (name, body) in files {
        let p = root.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    let r = extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let labels: BTreeMap<String, String> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let label = |id: &Value| {
        labels
            .get(id.as_str().unwrap_or(""))
            .cloned()
            .unwrap_or_default()
    };
    let out = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect();
    (out, r)
}

fn has(calls: &Calls, source: &str, target: &str) -> bool {
    calls.contains(&(source.to_string(), target.to_string()))
}

fn none_to(calls: &Calls, needle: &str) -> bool {
    !calls.iter().any(|(_, t)| t.contains(needle))
}

#[test]
fn source_qualified_static_call_needs_no_type_annotation() {
    let (c, _) = calls(&[
        ("fileb.ts", LOCAL_REPO),
        (
            "filea.ts",
            "import { Repo } from \"./fileb\";\nexport function run(): void { Repo.staticSave(); }\n",
        ),
    ]);
    assert!(has(&c, "run()", ".staticSave()"), "{c:?}");
}

#[test]
fn source_qualified_static_call_resolves_in_plain_js() {
    let (c, _) = calls(&[
        (
            "repo.js",
            "export class Repo {\n  static staticSave() {}\n}\n",
        ),
        (
            "app.js",
            "import { Repo } from \"./repo.js\";\nexport function run() { Repo.staticSave(); }\n",
        ),
    ]);
    assert!(has(&c, "run()", ".staticSave()"), "{c:?}");
}

#[test]
fn source_qualified_static_call_of_an_unimported_class_emits_no_edge() {
    let (c, _) = calls(&[
        ("fileb.ts", LOCAL_REPO),
        (
            "filea.ts",
            "export function run(): void { Repo.staticSave(); }\n",
        ),
    ]);
    assert!(none_to(&c, "staticSave"), "{c:?}");
}

#[test]
fn a_local_binding_hides_the_imported_class() {
    for run in [
        "export function run(Repo) { Repo.staticSave(); }",
        "export const run = (Repo) => { Repo.staticSave(); };",
        "export function run() { const Repo = pick(); Repo.staticSave(); }",
        "export function run(xs) { for (const Repo of xs) { Repo.staticSave(); } }",
        "export function run(Repo) { xs.forEach(() => Repo.staticSave()); }",
    ] {
        for typed in ["", "export function other(r: Repo): void { r.save(); }\n"] {
            let body = format!("import {{ Repo }} from \"./fileb\";\n{typed}{run}\n");
            let (c, _) = calls(&[("fileb.ts", LOCAL_REPO), ("filea.ts", &body)]);
            assert!(none_to(&c, "staticSave"), "{run} / {typed}: {c:?}");
        }
    }
}

#[test]
fn a_module_value_hides_the_imported_class() {
    for value in [
        "var Repo = pick();",
        "export var Repo = pick();",
        "function Repo() {}",
    ] {
        let body = format!(
            "import {{ Repo }} from \"./fileb\";\n{value}\nexport function run() {{ Repo.staticSave(); }}\n"
        );
        let (c, _) = calls(&[("fileb.ts", LOCAL_REPO), ("filea.ts", &body)]);
        assert!(none_to(&c, "staticSave"), "{value}: {c:?}");
    }
}

#[test]
fn a_module_variable_read_from_the_module_is_the_class() {
    for binding in [
        "const Repo = require(\"./fileb\").Repo;",
        "const { Repo } = require(\"./fileb\");",
        "const lib = require(\"./fileb\");\nconst { Repo } = lib;\nimport \"./fileb\";",
        "import * as ns from \"./fileb\";\nconst Repo = ns.Repo;",
    ] {
        let body = format!("{binding}\nexport function run() {{ Repo.staticSave(); }}\n");
        let (c, _) = calls(&[("fileb.ts", LOCAL_REPO), ("filea.ts", &body)]);
        assert!(has(&c, "run()", ".staticSave()"), "{binding}: {c:?}");
    }
}

#[test]
fn a_function_expression_name_hides_the_imported_class() {
    for run in [
        "export const run = function Repo() { Repo.staticSave(); };",
        "export function run() { go(function Repo() { Repo.staticSave(); }); }",
        "export function run() { go(function* Repo() { Repo.staticSave(); }); }",
    ] {
        let body = format!("import {{ Repo }} from \"./fileb\";\n{run}\n");
        let (c, _) = calls(&[("fileb.ts", LOCAL_REPO), ("filea.ts", &body)]);
        assert!(none_to(&c, "staticSave"), "{run}: {c:?}");
    }
}

#[test]
fn the_class_itself_is_not_a_shadow() {
    for source in [
        // The class's own name, inside it and beside it.
        "class Repo {\n  static staticSave() {}\n  static run() { Repo.staticSave(); }\n}\n",
        "class Repo {\n  static staticSave() {}\n}\nexport function run() { Repo.staticSave(); }\n",
        // A shadow in another function says nothing about this one.
        "class Repo {\n  static staticSave() {}\n}\nexport function other(Repo) { return Repo; }\n\
         export function run() { Repo.staticSave(); }\n",
    ] {
        let (c, _) = calls(&[("a.ts", source)]);
        assert!(
            c.iter()
                .any(|(s, t)| s.contains("run") && t == ".staticSave()"),
            "{source}: {c:?}"
        );
    }
}

// Static factory receivers (#2023, Graphify 0.9.129 #5889)

const SVC_CREATE: &str = "export class Svc {\n  static create(): Svc { return new Svc(); }\n  doThing(): number { return 1; }\n}\n";
const USE_CREATE: &str = "import { Svc } from \"./svc\";\nconst s = Svc.create();\nexport function usesFactory(): number { return s.doThing(); }\n";

#[test]
fn static_factory_with_return_annotation_resolves_cross_file() {
    let (c, _) = calls(&[("svc.ts", SVC_CREATE), ("use.ts", USE_CREATE)]);
    assert!(
        c.iter()
            .any(|(s, t)| s.contains("usesFactory") && t.contains("doThing")),
        "{c:?}"
    );
}

#[test]
fn static_factory_inferred_from_body_resolves_cross_file() {
    let (c, _) = calls(&[
        (
            "vectorstore.js",
            "class VectorStore {\n  static getSharedInstance(dir) {\n    return this._instance || (this._instance = new VectorStore(dir));\n  }\n  searchHybrid(query, limit) { return [query, limit]; }\n}\nmodule.exports = { VectorStore };\n",
        ),
        (
            "agentTools.js",
            "const { VectorStore } = require('./vectorstore');\nasync function doSearch() {\n  const store = VectorStore.getSharedInstance('/data');\n  return store.searchHybrid('q', 5);\n}\nmodule.exports = { doSearch };\n",
        ),
    ]);
    assert!(
        c.iter()
            .any(|(s, t)| s.contains("doSearch") && t.contains("searchHybrid")),
        "{c:?}"
    );
}

#[test]
fn static_factory_with_ambiguous_return_emits_no_edge() {
    let (c, _) = calls(&[
        (
            "svc.ts",
            "export class Svc {\n  static make(flag: boolean) { return flag ? new Svc() : new Other(); }\n  doThing(): number { return 1; }\n}\nexport class Other {}\n",
        ),
        (
            "use.ts",
            "import { Svc } from \"./svc\";\nconst s = Svc.make(true);\nexport function usesAmbiguous(): number { return s.doThing(); }\n",
        ),
    ]);
    assert!(
        !c.iter()
            .any(|(s, t)| s.contains("usesAmbiguous") && t.contains("doThing")),
        "{c:?}"
    );
}

#[test]
fn static_factory_confidence_is_inferred() {
    let (_, r) = calls(&[("svc.ts", SVC_CREATE), ("use.ts", USE_CREATE)]);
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
    let label = |v: &Value| labels.get(v.as_str().unwrap_or("")).copied().unwrap_or("");
    let hits: Vec<&Value> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && label(&e["source"]).contains("usesFactory")
                && label(&e["target"]).contains("doThing")
        })
        .collect();
    assert!(!hits.is_empty());
    assert!(
        hits.iter().all(|e| e["confidence"] == "INFERRED"),
        "{hits:?}"
    );
}

#[test]
fn static_factory_receiver_lowercase_object_is_not_a_factory() {
    let (c, _) = calls(&[
        (
            "svc.ts",
            "export class Svc {\n  doThing(): number { return 1; }\n}\n",
        ),
        (
            "use.ts",
            "import { Svc } from \"./svc\";\nconst factory = { make(): Svc { return new Svc(); } };\nconst s = factory.make();\nexport function usesLowercase(): number { return s.doThing(); }\n",
        ),
    ]);
    assert!(
        !c.iter()
            .any(|(s, t)| s.contains("usesLowercase") && t.contains("doThing")),
        "{c:?}"
    );
}
