// Adapted from Graphify 0.9.133 (fbf4246c, #6090; 34563e96, #6145; e33fddc4,
// #6124; 31362062, #6274), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_js_namespace_import_call_edges.py,
// tests/test_ts_inheritance.py, tests/test_ts_receiver_member_calls.py,
// tests/test_incremental_ts_factory_receiver.py
//! TypeScript and JavaScript: calls through `export * as ns`, bases written
//! `ns.Base`, capitalized `this` fields, and static factory receivers on an
//! incremental run.
mod compat133;
use compat133::*;
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const HELPERS: &str = "export function format(x: string) { return x.trim(); }\n";

#[test]
fn namespace_reexport_star_as_resolves_member_calls() {
    let barrel = ("barrel.ts", "export * as ns from './helpers';\n");
    let user =
        "import { ns } from './barrel';\nexport function go(x: string) { return ns.format(x); }\n";
    let renamed = "import { ns as api } from './rebarrel';\nexport function go(x: string) { return api.format(x); }\n";
    for files in [
        vec![("helpers.ts", HELPERS), barrel, ("user.ts", user)],
        vec![
            ("helpers.ts", HELPERS),
            barrel,
            ("rebarrel.ts", "export { ns } from './barrel';\n"),
            ("user.ts", renamed),
        ],
    ] {
        let result = run(&files);
        let hits: Vec<_> = edges(&result)
            .iter()
            .filter(|e| {
                e["relation"] == "calls"
                    && label_of(&result, e["source"].as_str().unwrap()) == "go()"
            })
            .map(|e| {
                (
                    label_of(&result, e["target"].as_str().unwrap()),
                    e["confidence"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(hits, [("format()".to_string(), "EXTRACTED".to_string())]);
        // The caller alone, or the helper alone, edited.
        let last = files.last().unwrap();
        let edited = format!("{}// edited\n", last.1);
        let helper = format!("{HELPERS}// edited\n");
        let (_, edges) = matches_full_build(
            &files,
            &[&[(last.0, Some(&edited))], &[("helpers.ts", Some(&helper))]],
        );
        assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 1);
    }
}

#[test]
fn namespace_reexport_shadowed_receiver_has_no_call_edge() {
    let result = run(&[
        ("helpers.ts", HELPERS),
        ("barrel.ts", "export * as ns from './helpers';\n"),
        (
            "user.ts",
            "import { ns } from './barrel';\nexport function control(x: string) { return ns.format(x); }\nexport function go(ns: { format(x: string): string }) { return ns.format('a'); }\n",
        ),
    ]);
    assert!(calls(&result, "control()", "format()"));
    assert!(!calls(&result, "go()", "format()"));
}

fn heritage(result: &Value, source: (&str, &str), target: (&str, &str), relation: &str) -> bool {
    id_pairs(result, relation).iter().any(|(s, t)| {
        (source_of(result, s).as_str(), label_of(result, s).as_str()) == source
            && (source_of(result, t).as_str(), label_of(result, t).as_str()) == target
    })
}

#[test]
fn namespace_qualified_class_and_interface_heritage() {
    let derived = "import * as base from './base';\nexport class Dog extends base.Animal implements base.Walker { walk() {} }\nexport interface FastWalker extends base.Walker { run(): void; }\n";
    let files = [
        (
            "src/base.ts",
            "export class Animal {}\nexport interface Walker { walk(): void; }\n",
        ),
        ("src/derived.ts", derived),
        ("src/base.js", "export class JsAnimal {}\n"),
        (
            "src/derived.js",
            "import * as base from './base.js';\nexport class JsDog extends base.JsAnimal {}\n",
        ),
    ];
    let result = run(&files);
    for (source, target, relation) in [
        (
            ("src/derived.ts", "Dog"),
            ("src/base.ts", "Animal"),
            "inherits",
        ),
        (
            ("src/derived.ts", "Dog"),
            ("src/base.ts", "Walker"),
            "implements",
        ),
        (
            ("src/derived.ts", "FastWalker"),
            ("src/base.ts", "Walker"),
            "inherits",
        ),
        (
            ("src/derived.js", "JsDog"),
            ("src/base.js", "JsAnimal"),
            "inherits",
        ),
    ] {
        assert!(
            heritage(&result, source, target, relation),
            "{source:?} {relation}"
        );
    }
    let edited = format!("{derived}// edited\n");
    matches_full_build(&files, &[&[("src/derived.ts", Some(&edited))]]);
}

#[test]
fn namespace_qualified_heritage_binds_only_its_own_namespace() {
    let result = run(&[
        ("src/base.ts", "export class Animal {}\n"),
        ("src/other.ts", "export class Plant {}\n"),
        (
            "src/derived.ts",
            "import * as base from './base';\nimport * as other from './other';\nclass Base {}\nexport class LocalChild extends Base {}\nexport class Dog extends base.Animal {}\nexport class Stray extends other.Animal {}\nexport class QualifiedChild extends other.Base {}\n",
        ),
    ]);
    let derived = |name: &'static str| ("src/derived.ts", name);
    let animal = ("src/base.ts", "Animal");
    assert!(heritage(&result, derived("Dog"), animal, "inherits"));
    assert!(!heritage(&result, derived("Stray"), animal, "inherits"));
    // A qualified base never falls back to a class of this file.
    let base = derived("Base");
    assert!(heritage(&result, derived("LocalChild"), base, "inherits"));
    assert!(!heritage(
        &result,
        derived("QualifiedChild"),
        base,
        "inherits"
    ));
}

#[test]
fn dollar_prefixed_heritage_name_resolves() {
    let result = run(&[
        ("src/base.ts", "export class $Animal {}\n"),
        (
            "src/derived.ts",
            "import * as base from './base';\nclass $Local {}\nexport class LocalDog extends $Local {}\nexport class NsDog extends base.$Animal {}\n",
        ),
    ]);
    assert!(heritage(
        &result,
        ("src/derived.ts", "LocalDog"),
        ("src/derived.ts", "$Local"),
        "inherits"
    ));
    assert!(heritage(
        &result,
        ("src/derived.ts", "NsDog"),
        ("src/base.ts", "$Animal"),
        "inherits"
    ));
}

/// Graphicle: a base wrapped before its dot is the same base.
#[test]
fn a_qualified_heritage_name_may_span_lines() {
    let result = run(&[
        (
            "src/base.ts",
            "export class Animal {}\nexport interface Walker { walk(): void; }\n",
        ),
        (
            "src/derived.ts",
            "import * as base from './base';\nexport class Dog extends base\n  .Animal {}\nexport interface Fast extends base\n  .Walker { run(): void; }\n",
        ),
    ]);
    for (source, target) in [("Dog", "Animal"), ("Fast", "Walker")] {
        assert!(
            heritage(
                &result,
                ("src/derived.ts", source),
                ("src/base.ts", target),
                "inherits"
            ),
            "{source}"
        );
    }
}

#[test]
fn capitalized_this_field_is_not_a_type_qualified_call() {
    let result = run(&[
        ("room.ts", "export class GameRoom { endGame() {} }\n"),
        (
            "manager.ts",
            "import type { GameRoom } from \"./room\";\nclass Host { static endGame() {} }\nexport class DisconnectManager {\n  constructor(private Host: GameRoom) {}\n  disconnect() { this.Host.endGame(); }\n  direct() { Host.endGame(); }\n}\nexport class Untyped {\n  Host: any;\n  run() { this.Host.endGame(); }\n}\nexport function loose(this: any, Host: GameRoom) { this.Host.endGame(); }\n",
        ),
    ]);
    let owners = owners(&result);
    let found: BTreeSet<(String, String, String)> = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && label_of(&result, e["target"].as_str().unwrap()) == ".endGame()"
        })
        .map(|e| {
            (
                label_of(&result, e["source"].as_str().unwrap()),
                owners[e["target"].as_str().unwrap()].clone(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let call = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(
        found,
        BTreeSet::from([
            call(".disconnect()", "GameRoom", "INFERRED"),
            call(".direct()", "Host", "EXTRACTED"),
        ])
    );
}

#[test]
fn capitalized_js_field_uses_its_constructor_assignment() {
    let result = run(&[
        (
            "repo.js",
            "export class Repo { save() {} static staticSave() {} }\n",
        ),
        (
            "app.js",
            "import { Repo } from \"./repo.js\";\nexport class App {\n  constructor() { this.Repo = new Repo(); }\n  run() { this.Repo.save(); }\n}\nexport class Bare { untyped() { this.Repo.staticSave(); } }\nexport function direct() { Repo.staticSave(); }\n",
        ),
    ]);
    assert!(calls(&result, ".run()", ".save()"));
    assert!(calls(&result, "direct()", ".staticSave()"));
    assert!(!calls(&result, ".untyped()", ".staticSave()"));
}

const SVC_TS: &str = "export class Svc {\n  static create(): Svc { return new Svc(); }\n  go(): number { return 1; }\n}\n";
const USE_TS: &str = "import { Svc } from './svc';\n\nexport function run() {\n  const s = Svc.create();\n  return s.go();\n}\n";
const SVC_JS: &str =
    "export class Svc {\n  static create() { return new Svc(); }\n  go() { return 1; }\n}\n";

#[test]
fn factory_receiver_matches_a_full_build() {
    let inferred = SVC_TS.replace("create(): Svc", "create()");
    let use_js = USE_TS.replace("'./svc'", "'./svc.js'");
    let touched = |text: &str| format!("{text}// edit\n");
    let (use_edit, js_edit, svc_edit) = (touched(USE_TS), touched(&use_js), touched(SVC_TS));
    let untyped = SVC_TS.replace(
        "create(): Svc { return new Svc(); }",
        "create(): any { return null; }",
    );
    let resolves = |before: &[(&str, &str)], step: &[(&str, Option<&str>)]| {
        matches_full_build(before, &[step]).1.iter().any(|e| {
            (e.0.as_str(), e.1.as_str(), e.2.as_str()) == ("use_run", "svc_svc_go", "calls")
        })
    };
    let ts = [("svc.ts", SVC_TS), ("use.ts", USE_TS)];
    assert!(resolves(&ts, &[("use.ts", Some(&use_edit))]));
    assert!(resolves(
        &[("svc.ts", &inferred), ("use.ts", USE_TS)],
        &[("use.ts", Some(&use_edit))]
    ));
    assert!(resolves(
        &[("svc.js", SVC_JS), ("use.js", &use_js)],
        &[("use.js", Some(&js_edit))]
    ));
    assert!(resolves(&[("svc.ts", SVC_TS)], &[("use.ts", Some(USE_TS))]));
    assert!(resolves(&ts, &[("svc.ts", Some(&svc_edit))]));
    // Once `create` names no class, neither build types `s`.
    assert!(!resolves(
        &ts,
        &[("svc.ts", Some(&untyped)), ("use.ts", Some(&use_edit))]
    ));
}

#[test]
fn class_node_carries_its_static_returns() {
    let svc = format!(
        "{SVC_TS}export class Other {{\n  static make() {{ return new Svc(); }}\n  static none() {{ return 1; }}\n}}\nexport function svc() {{ return 1; }}\n"
    );
    let result = run(&[("svc.ts", &svc)]);
    assert_eq!(
        node(&result, "Svc")["_ts_static_returns"],
        json!({"Svc": {"create": "Svc"}})
    );
    assert_eq!(
        node(&result, "Other")["_ts_static_returns"],
        json!({"Other": {"make": "Svc"}})
    );
    for n in nodes(&result) {
        if n["label"] != "Svc" && n["label"] != "Other" {
            assert!(n.get("_ts_static_returns").is_none(), "{n}");
        }
    }
}

#[test]
fn context_class_node_types_the_factory_receiver() {
    let corpus = Corpus::new();
    let paths = write_all(&corpus, &[("svc.ts", SVC_TS), ("use.ts", USE_TS)]);
    let full = corpus.extract(&paths);
    let call = |result: &Value| -> Vec<Value> {
        edges(result)
            .iter()
            .filter(|e| {
                e["source"] == "use_run" && e["target"] == "svc_svc_go" && e["relation"] == "calls"
            })
            .map(|e| e["confidence"].clone())
            .collect()
    };
    assert_eq!(call(&full).len(), 1);
    let of_svc = |items: &Vec<Value>| -> Vec<Value> {
        items
            .iter()
            .filter(|v| {
                v["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with("svc.ts"))
            })
            .cloned()
            .collect()
    };
    let context_nodes = of_svc(nodes(&full));
    let context_edges = of_svc(edges(&full));
    let alone = |nodes: Vec<Value>| {
        call(
            &extract(
                &paths[1..],
                &ExtractOptions {
                    resolution_context_nodes: nodes,
                    resolution_context_edges: context_edges.clone(),
                    ..corpus.options()
                },
            )
            .unwrap(),
        )
    };
    assert_eq!(alone(context_nodes.clone()), call(&full));
    // Without the marker the context says nothing about `create`.
    let stripped = context_nodes
        .into_iter()
        .map(|mut n| {
            n.as_object_mut()
                .unwrap()
                .shift_remove("_ts_static_returns");
            n
        })
        .collect();
    assert_eq!(alone(stripped), Vec::<Value>::new());
}
