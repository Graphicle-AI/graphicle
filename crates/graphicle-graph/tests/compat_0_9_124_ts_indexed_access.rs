// Adapted from Graphify 0.9.124 (a15de948, #5604), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_indexed_access_properties.py
//! TypeScript callable properties typed through same-file indexed access
//! (#5599) are methods of their interface or object type alias, so typed
//! calls reach them; ambiguous, external, cyclic or non-callable lookups
//! stay plain properties.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, text)| {
            let p = root.join(name);
            fs::write(&p, text).unwrap();
            p
        })
        .collect();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn base(v: &Value) -> String {
    text(v).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

/// `_calls`: (caller label, callee label, callee file name, confidence).
fn calls(result: &Value) -> BTreeSet<(String, String, String, String)> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let s = &nodes[e["source"].as_str().unwrap()];
            let t = &nodes[e["target"].as_str().unwrap()];
            (
                text(&s["label"]),
                text(&t["label"]),
                base(&t["source_file"]),
                text(&e["confidence"]),
            )
        })
        .collect()
}

/// (owner label, member label, member location) of every method edge.
fn methods_at(result: &Value) -> BTreeSet<(String, String, String)> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            let s = &nodes[e["source"].as_str().unwrap()];
            let t = &nodes[e["target"].as_str().unwrap()];
            (
                text(&s["label"]),
                text(&t["label"]),
                text(&t["source_location"]),
            )
        })
        .collect()
}

fn methods(result: &Value) -> BTreeSet<(String, String)> {
    methods_at(result)
        .into_iter()
        .map(|(a, b, _)| (a, b))
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn owned_by(methods: &BTreeSet<(String, String)>, owners: &[&str]) -> usize {
    methods
        .iter()
        .filter(|m| owners.contains(&m.0.as_str()))
        .count()
}

fn has_call(
    calls: &BTreeSet<(String, String, String, String)>,
    caller: &str,
    target: &str,
) -> bool {
    calls.contains(&(
        caller.to_string(),
        target.to_string(),
        "ports.ts".to_string(),
        "INFERRED".to_string(),
    ))
}

#[test]
fn indexed_access_property_on_interface_links_typed_call() {
    let result = run(&[
        (
            "ports.ts",
            "interface Store { run(): number }\nexport interface Api { dispatch: Store['run'] }\n",
        ),
        (
            "caller.ts",
            "import type { Api } from './ports';\nexport const call = (api: Api) => api.dispatch();\n",
        ),
    ]);
    let calls = calls(&result);
    assert!(has_call(&calls, "call()", ".dispatch()"), "{calls:?}");
    assert!(!calls.iter().any(|c| c.1 == ".run()"), "{calls:?}");
}

#[test]
fn indexed_access_callable_properties_across_interfaces_and_aliases() {
    let result = run(&[(
        "ports.ts",
        "interface Leaf { exec(): void }\n\
         interface Store {\n\
         \x20 run(): number;\n\
         \x20 doubleQuoted: () => number;\n\
         \x20 nested: { sub(): void };\n\
         \x20 leaf: Leaf;\n\
         \x20 count: number;\n\
         }\n\
         export interface InterfaceApi {\n\
         \x20 dispatch: Store['run'];\n\
         \x20 quoted: Store[\"doubleQuoted\"];\n\
         \x20 chained: Store['nested']['sub'];\n\
         \x20 viaMember: (Store['leaf']['exec']);\n\
         \x20 value: Store['count'];\n\
         }\n\
         export type AliasApi = Readonly<{\n\
         \x20 dispatch: Store['run'];\n\
         \x20 chained: Store['leaf']['exec'];\n\
         \x20 value: Store['count'];\n\
         }>;\n",
    )]);
    let expected: BTreeSet<(String, String, String)> = [
        ("Store", ".run()", "L3"),
        ("Leaf", ".exec()", "L1"),
        ("InterfaceApi", ".dispatch()", "L10"),
        ("InterfaceApi", ".quoted()", "L11"),
        ("InterfaceApi", ".chained()", "L12"),
        ("InterfaceApi", ".viaMember()", "L13"),
        ("AliasApi", ".dispatch()", "L17"),
        ("AliasApi", ".chained()", "L18"),
    ]
    .iter()
    .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
    .collect();
    assert_eq!(methods_at(&result), expected);
}

#[test]
fn indexed_access_fail_closed_cases_and_member_salting() {
    let result = run(&[(
        "ports.ts",
        "import type { External } from './external';\n\
         interface CycleA { f: CycleB['g'] }\n\
         interface CycleB { g: CycleA['f'] }\n\
         interface GenericStore<T> { run(): T }\n\
         interface Store { run(): number; count: number }\n\
         export interface Shadowed<Store> {\n\
         \x20 shadowed: Store['run'];\n\
         }\n\
         export interface Bad {\n\
         \x20 external: External['run'];\n\
         \x20 missing: Store['nope'];\n\
         \x20 unionKey: Store['run' | 'count'];\n\
         \x20 genericUnapplied: GenericStore['run'];\n\
         \x20 cycle: CycleA['f'];\n\
         \x20 nested: { inner: Store['run'] };\n\
         }\n\
         export interface Colliding {\n\
         \x20 dispatch(): void;\n\
         \x20 _dispatch: Store['run'];\n\
         }\n",
    )]);
    let methods = methods_at(&result);
    let has = |a: &str, b: &str, c: &str| methods.contains(&(a.into(), b.into(), c.into()));
    assert!(has("Store", ".run()", "L5"), "{methods:?}");
    assert!(has("Colliding", ".dispatch()", "L18"), "{methods:?}");
    assert!(has("Colliding", "._dispatch()", "L19"), "{methods:?}");
    let bad: Vec<_> = methods
        .iter()
        .filter(|m| ["Shadowed", "Bad", "CycleA", "CycleB"].contains(&m.0.as_str()))
        .collect();
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn indexed_access_escaped_string_literal_keys_and_fail_closed() {
    let result = run(&[
        (
            "ports.ts",
            r#"interface Base {
  run(): void;
}
export interface Api {
  run: Base['run'];
  hexRun: Base["\x72un"];
  braceRun: Base['\u{72}un'];
  midRun: Base['run'];
}
export interface BadEscapes {
  badSurrogate: Base['\uD800'];
  badOctal: Base['\1'];
  badHex: Base['\xZZ'];
}
"#,
        ),
        (
            "caller.ts",
            "import type { Api } from './ports';\n\
             export const invokeAll = (api: Api) => {\n\
             \x20 api.run();\n\
             \x20 api.hexRun();\n\
             \x20 api.braceRun();\n\
             \x20 api.midRun();\n\
             };\n",
        ),
    ]);
    let methods = methods(&result);
    assert!(
        pairs(&[
            ("Api", ".run()"),
            ("Api", ".hexRun()"),
            ("Api", ".braceRun()"),
            ("Api", ".midRun()"),
        ])
        .is_subset(&methods),
        "{methods:?}"
    );
    assert_eq!(owned_by(&methods, &["BadEscapes"]), 0, "{methods:?}");
    let calls = calls(&result);
    for target in [".run()", ".hexRun()", ".braceRun()", ".midRun()"] {
        assert!(
            has_call(&calls, "invokeAll()", target),
            "{target}: {calls:?}"
        );
    }
}

#[test]
fn indexed_access_inherited_interface_members_and_shadowing() {
    let result = run(&[
        (
            "ports.ts",
            "interface Base { run(): void; }\n\
             interface Child extends Base { label: string; }\n\
             interface ShadowChild extends Base { run: string; }\n\
             interface CycA extends CycB {}\n\
             interface CycB extends CycA {}\n\
             export interface Runner { execute: Child['run']; }\n\
             export interface BadRunner { execute: ShadowChild['run']; }\n\
             export interface CycHolder { run: CycA['run']; }\n",
        ),
        (
            "caller.ts",
            "import type { Runner } from './ports';\nexport const call = (r: Runner) => r.execute();\n",
        ),
    ]);
    let methods = methods(&result);
    assert!(
        methods.contains(&("Runner".into(), ".execute()".into())),
        "{methods:?}"
    );
    assert_eq!(
        owned_by(&methods, &["BadRunner", "CycHolder"]),
        0,
        "{methods:?}"
    );
    let calls = calls(&result);
    assert!(has_call(&calls, "call()", ".execute()"), "{calls:?}");
}

#[test]
fn indexed_access_surrogate_pair_keys_and_lone_surrogates_fail_closed() {
    let result = run(&[
        (
            "ports.ts",
            r#"interface Base {
  "🚀"(): void;
  "🚀_go": () => void;
  "\uD83D"(): void;
}
export interface Api {
  rocket: Base['🚀'];
  rocketGo: Base['🚀_go'];
  rocketFromRaw: Base['🚀_go'];
  rocketBraced: Base['\u{1F680}'];
  rocketBracedPair: Base['\u{D83D}\u{DE80}'];
  rocketContinued: Base['\uD83D\
\uDE80'];
}
export type AliasApi = {
  rocket: Base['🚀'];
};
export interface BadSurrogates {
  loneHigh: Base['\uD83D'];
  loneLow: Base['\uDE80'];
  reversedPair: Base['\uDE80\uD83D'];
  doubleHigh: Base['\uD83D🚀'];
  brokenByChar: Base['\uD83Dx\uDE80'];
  brokenByEscape: Base['\uD83DA'];
  loneBraced: Base['\u{D800}'];
  loneHighLineCont: Base['\uD83D\
'];
  escapedBackslash: Base['\\uD83D\\uDE80'];
}
"#,
        ),
        (
            "caller.ts",
            "import type { Api, AliasApi } from './ports';\n\
             export const launch = (api: Api, alias: AliasApi) => {\n\
             \x20 api.rocket();\n\
             \x20 api.rocketGo();\n\
             \x20 api.rocketFromRaw();\n\
             \x20 api.rocketBraced();\n\
             \x20 api.rocketBracedPair();\n\
             \x20 api.rocketContinued();\n\
             \x20 alias.rocket();\n\
             };\n",
        ),
    ]);
    let methods = methods(&result);
    assert!(
        pairs(&[
            ("Api", ".rocket()"),
            ("Api", ".rocketGo()"),
            ("Api", ".rocketFromRaw()"),
            ("Api", ".rocketBraced()"),
            ("Api", ".rocketBracedPair()"),
            ("Api", ".rocketContinued()"),
            ("AliasApi", ".rocket()"),
        ])
        .is_subset(&methods),
        "{methods:?}"
    );
    assert_eq!(owned_by(&methods, &["BadSurrogates"]), 0, "{methods:?}");
    let calls = calls(&result);
    for target in [
        ".rocket()",
        ".rocketGo()",
        ".rocketFromRaw()",
        ".rocketBraced()",
        ".rocketBracedPair()",
        ".rocketContinued()",
    ] {
        assert!(has_call(&calls, "launch()", target), "{target}: {calls:?}");
    }
}

#[test]
fn indexed_access_applied_generic_inherited_interfaces_and_fail_closed() {
    let result = run(&[
        (
            "ports.ts",
            "interface Base<T> {\n\
             \x20 run(): T;\n\
             \x20 handler: T;\n\
             }\n\
             interface Pair<A, B> {\n\
             \x20 first(): A;\n\
             \x20 second: B;\n\
             }\n\
             interface Child extends Base<number> {}\n\
             interface CallableChild extends Base<() => void> {}\n\
             interface NonCallableChild extends Base<number> {}\n\
             interface Mid<U> extends Base<U> {}\n\
             interface Leaf extends Mid<() => void> {}\n\
             interface WithDefault<T, U = () => void> {\n\
             \x20 fallback: U;\n\
             \x20 primary: T;\n\
             }\n\
             interface DefChild extends WithDefault<number> {}\n\
             interface Store { run(): void; }\n\
             interface Outer<X> { inner: X; }\n\
             interface NonGen { run(): void; }\n\
             interface CycG<T> extends CycG<T> {}\n\
             type Box<T> = { fn: T };\n\
             export interface Runner {\n\
             \x20 execute: Child['run'];\n\
             \x20 handle: CallableChild['handler'];\n\
             \x20 leafHandle: Leaf['handler'];\n\
             \x20 defaultFallback: DefChild['fallback'];\n\
             \x20 directRun: Base<number>['run'];\n\
             \x20 directHandler: Base<() => void>['handler'];\n\
             \x20 aliasFn: Box<() => void>['fn'];\n\
             \x20 chained: Outer<Store>['inner']['run'];\n\
             }\n\
             export interface FailClosed {\n\
             \x20 nonCallable: NonCallableChild['handler'];\n\
             \x20 unapplied: Base['run'];\n\
             \x20 tooManyArgs: Base<number, string>['run'];\n\
             \x20 missingReqArg: Pair<number>['first'];\n\
             \x20 nonGenWithArgs: NonGen<number>['run'];\n\
             \x20 cyclicGeneric: CycG<number>['run'];\n\
             }\n",
        ),
        (
            "caller.ts",
            "import type { Runner } from './ports';\n\
             export const callAll = (r: Runner) => {\n\
             \x20 r.execute();\n\
             \x20 r.handle();\n\
             \x20 r.leafHandle();\n\
             \x20 r.defaultFallback();\n\
             \x20 r.directRun();\n\
             \x20 r.directHandler();\n\
             \x20 r.aliasFn();\n\
             \x20 r.chained();\n\
             };\n",
        ),
    ]);
    let methods = methods(&result);
    let targets = [
        ".execute()",
        ".handle()",
        ".leafHandle()",
        ".defaultFallback()",
        ".directRun()",
        ".directHandler()",
        ".aliasFn()",
        ".chained()",
    ];
    let expected: Vec<(&str, &str)> = targets.iter().map(|t| ("Runner", *t)).collect();
    assert!(pairs(&expected).is_subset(&methods), "{methods:?}");
    assert_eq!(owned_by(&methods, &["FailClosed"]), 0, "{methods:?}");
    let calls = calls(&result);
    for target in targets {
        assert!(has_call(&calls, "callAll()", target), "{target}: {calls:?}");
    }
}
