// Adapted from Graphify 0.9.122 (859f56ea, a6f205d2), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_object_alias_methods.py,
// tests/test_ts_typed_property_receivers.py (0.9.123: 809666e5, #5585)
//! TypeScript object type aliases: function-typed properties are members
//! (#5525), and a `const alias = parameter.property` of a typed parameter
//! resolves its calls through the property's declared type (#5529).
use graphicle::api::{ExtractOptions, extract};
use graphicle::extract_languages::extract_language;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn method_edges(path: &Path, source: &str) -> BTreeSet<(String, String, String)> {
    fs::write(path, source).unwrap();
    let result = extract_language(path, "JS");
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut methods = BTreeSet::new();
    for e in result["edges"].as_array().unwrap() {
        if e["relation"] != "method" {
            continue;
        }
        let owner = &nodes[e["source"].as_str().unwrap()];
        let method = &nodes[e["target"].as_str().unwrap()];
        methods.insert((
            owner["label"].as_str().unwrap().to_string(),
            method["label"].as_str().unwrap().to_string(),
            method["source_location"].as_str().unwrap().to_string(),
        ));
    }
    methods
}

fn options(root: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.join("cache")),
        parallel: false,
        ..Default::default()
    }
}

fn label(n: &Value) -> String {
    n["label"].as_str().unwrap_or("").to_string()
}

fn base_name(n: &Value) -> String {
    let file = n["source_file"].as_str().unwrap_or("");
    file.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

#[test]
fn object_type_aliases_keep_direct_callable_properties() {
    for suffix in [".ts", ".tsx"] {
        let (_dir, root) = tmp();
        let methods = method_edges(
            &root.join(format!("ports{suffix}")),
            "interface InterfacePort { callback: () => number }\n\
             type AliasPort = {\n\
             \x20 read: () => number;\n\
             \x20 readonly maybeRead?: (/* annotated */ () => number);\n\
             \x20 name: string;\n\
             \x20 inner: { nested: () => number };\n\
             \x20 fallback: (() => number) | undefined;\n\
             };\n\
             type ReadonlyPort = Readonly<{\n\
             \x20 read: () => number;\n\
             }>;\n",
        );
        let expected: BTreeSet<_> = [
            ("AliasPort", ".read()", "L3"),
            ("AliasPort", ".maybeRead()", "L4"),
            ("ReadonlyPort", ".read()", "L10"),
        ]
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
        assert_eq!(methods, expected, "{suffix}");
    }
}

#[test]
fn imported_alias_callable_properties_resolve_to_distinct_members() {
    let (_dir, root) = tmp();
    let ports = root.join("ports.ts");
    fs::write(
        &ports,
        "export type Port = Readonly<{ read(): number; _read: () => number }>;\n",
    )
    .unwrap();
    let caller = root.join("caller.ts");
    fs::write(
        &caller,
        "import type { Port } from './ports';\n\
         function _read() { return 0; }\n\
         function useBare() { return _read(); }\n\
         function useMethod(port: Port) { return port.read(); }\n\
         function useProperty(port: Port) { return port._read(); }\n",
    )
    .unwrap();
    let result = extract(&[ports, caller], &options(&root)).unwrap();
    let labels: BTreeMap<String, String> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), label(n)))
        .collect();
    let edges = result["edges"].as_array().unwrap();
    let get = |e: &Value, k: &str| {
        labels
            .get(e[k].as_str().unwrap_or(""))
            .cloned()
            .unwrap_or_default()
    };
    let methods: BTreeSet<String> = edges
        .iter()
        .filter(|e| e["relation"] == "method" && get(e, "source") == "Port")
        .map(|e| get(e, "target"))
        .collect();
    assert_eq!(
        methods,
        [".read()", "._read()"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    let calls: BTreeSet<(String, String)> = edges
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (get(e, "source"), get(e, "target")))
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("useBare()", "_read()"),
        ("useMethod()", ".read()"),
        ("useProperty()", "._read()"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(calls, expected);
}

type CallRow = (String, String, Option<String>, String, String);

/// `_calls`: (caller label, target file name, target owner label, target
/// label, call line) of every `calls` edge of `caller.ts`.
fn calls(source: &str, incremental: bool) -> BTreeSet<CallRow> {
    calls_with(source, incremental, &[], None)
}

/// `_calls` (0.9.123, 809666e5): the shared files, then `extra`, then the
/// caller; with `confidence`, every call edge must carry it.
fn calls_with(
    source: &str,
    incremental: bool,
    extra: &[(&str, &str)],
    confidence: Option<&str>,
) -> BTreeSet<CallRow> {
    let (_dir, root) = tmp();
    let mut files = vec![
        (
            "ports.ts",
            "export type Port = Readonly<{ inspect(): number; redeem(): number }>;\n\
             export interface OtherPort { inspect(): number }\n",
        ),
        ("other.ts", "export interface Port { inspect(): number }\n"),
    ];
    files.extend(extra.iter().copied());
    files.push(("caller.ts", source));
    let paths = files
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            fs::write(&path, text).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let last = paths.len() - 1;
    let (result, nodes, ownership) = if incremental {
        let baseline = extract(&paths[..last], &options(&root)).unwrap();
        let result = extract(
            &paths[last..],
            &ExtractOptions {
                resolution_context_nodes: baseline["nodes"].as_array().unwrap().clone(),
                resolution_context_edges: baseline["edges"].as_array().unwrap().clone(),
                ..options(&root)
            },
        )
        .unwrap();
        let mut nodes = BTreeMap::new();
        for n in baseline["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .chain(result["nodes"].as_array().unwrap())
        {
            nodes.insert(n["id"].as_str().unwrap().to_string(), n.clone());
        }
        let mut ownership = baseline["edges"].as_array().unwrap().clone();
        ownership.extend(result["edges"].as_array().unwrap().iter().cloned());
        (result, nodes, ownership)
    } else {
        let result = extract(&paths, &options(&root)).unwrap();
        let nodes = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
            .collect::<BTreeMap<_, _>>();
        let ownership = result["edges"].as_array().unwrap().clone();
        (result, nodes, ownership)
    };
    let owners: BTreeMap<String, String> = ownership
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label(&nodes[e["source"].as_str().unwrap()]),
            )
        })
        .collect();
    let call_edges = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .collect::<Vec<_>>();
    if let Some(confidence) = confidence {
        assert!(
            call_edges.iter().all(|e| e["confidence"] == confidence),
            "{call_edges:?}"
        );
    }
    call_edges
        .into_iter()
        .map(|e| {
            let target = e["target"].as_str().unwrap();
            (
                label(&nodes[e["source"].as_str().unwrap()]),
                base_name(&nodes[target]),
                owners.get(target).cloned(),
                label(&nodes[target]),
                e["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn rows(items: &[(&str, &str, &str, &str, &str)]) -> BTreeSet<CallRow> {
    items
        .iter()
        .map(|(a, b, c, d, e)| {
            (
                a.to_string(),
                b.to_string(),
                Some(c.to_string()),
                d.to_string(),
                e.to_string(),
            )
        })
        .collect()
}

#[test]
fn property_alias_resolves_calls_in_callback() {
    for annotation in [
        "{ authority: Port }",
        "Readonly<{ authority: Port }>",
        "Ports",
    ] {
        for incremental in [false, true] {
            let source = format!(
                "import type {{ Port }} from './ports';\n\
                 type Ports = Readonly<{{ authority: Port }}>;\n\
                 export const acquire = (ports: {annotation}) => {{\n\
                 \x20 const label = 'acquirer', authority = ports.authority;\n\
                 \x20 const run = trace(function* () {{\n\
                 \x20   yield* effect(() => authority.inspect());\n\
                 \x20   yield* effect(() => authority.redeem());\n\
                 \x20 }});\n\
                 \x20 return {{ label, run }};\n\
                 }};\n"
            );
            assert_eq!(
                calls(&source, incremental),
                rows(&[
                    ("acquire()", "ports.ts", "Port", ".inspect()", "L6"),
                    ("acquire()", "ports.ts", "Port", ".redeem()", "L7"),
                ]),
                "{annotation} incremental={incremental}"
            );
        }
    }
}

#[test]
fn property_alias_uses_lexical_bindings_at_declaration_and_call() {
    let source = "import type { Port, OtherPort } from './ports';\n\
function first(ports: { authority: Port }) {\n\
  const authority = ports.authority;\n\
  function shadowed(authority) { authority.inspect(); }\n\
  {\n\
    const authority = {};\n\
    authority.inspect();\n\
  }\n\
  function inner(ports: { authority: OtherPort }) {\n\
    const authority = ports.authority;\n\
    authority.inspect();\n\
  }\n\
  authority.inspect();\n\
}\n\
function second(ports) {\n\
  const authority = ports.authority;\n\
  authority.inspect();\n\
}\n\
function shadowedSource(ports: { authority: Port }) {\n\
  {\n\
    const ports = { authority: {} };\n\
    const authority = ports.authority;\n\
    authority.inspect();\n\
  }\n\
}\n";
    assert_eq!(
        calls(source, false),
        rows(&[
            ("inner()", "ports.ts", "OtherPort", ".inspect()", "L11"),
            ("first()", "ports.ts", "Port", ".inspect()", "L13"),
        ])
    );
}

#[test]
fn property_alias_takes_precedence_over_file_wide_receiver_type() {
    let source = "import type { OtherPort } from './ports';\n\
type LocalPort = { inspect(): number };\n\
function direct(authority: OtherPort) { return authority.inspect(); }\n\
function acquire(ports: { authority: LocalPort }) {\n\
  const authority = ports.authority;\n\
  return authority.inspect();\n\
}\n";
    assert_eq!(
        calls(source, false),
        rows(&[
            ("direct()", "ports.ts", "OtherPort", ".inspect()", "L3"),
            ("acquire()", "caller.ts", "LocalPort", ".inspect()", "L6"),
        ])
    );
}

#[test]
fn unsupported_shapes_do_not_guess_from_property_or_method_name() {
    let source = "import type { OtherPort } from './ports';\n\
function noImport(ports: { authority: Port }) {\n\
  const authority = ports.authority;\n\
  authority.inspect();\n\
}\n\
function typeParameter<OtherPort>(ports: { authority: OtherPort }) {\n\
  const authority = ports.authority;\n\
  authority.inspect();\n\
}\n\
function shadowedReadonly<Readonly>(ports: Readonly<{ authority: OtherPort }>) {\n\
  const authority = ports.authority;\n\
  authority.inspect();\n\
}\n\
function mutable(ports: { authority: OtherPort }) {\n\
  let authority = ports.authority;\n\
  authority.inspect();\n\
}\n\
function missingMember(ports: { authority: OtherPort }) {\n\
  const authority = ports.authority;\n\
  authority._inspect();\n\
}\n\
function beforeDeclaration(ports: { authority: OtherPort }) {\n\
  authority.inspect();\n\
  const authority = ports.authority;\n\
}\n";
    assert_eq!(calls(source, false), BTreeSet::new());
}

#[test]
fn direct_property_call_resolves_exact_member_in_callback() {
    for annotation in [
        "{ authority: Port; fallback?: OtherPort }",
        "Readonly<{ authority: Port; fallback?: OtherPort }>",
        "Ports",
        "PortInterface",
    ] {
        let source = format!(
            "import type {{ Port, OtherPort }} from './ports';\n\
             type Ports = Readonly<{{ authority: Port; fallback?: OtherPort }}>;\n\
             interface PortInterface {{ authority: Port; fallback?: OtherPort }}\n\
             export const resolve = (ports: {annotation}) => [\n\
             \x20 () => ports.authority.inspect(),\n\
             \x20 () => ports.fallback!.inspect(),\n\
             ];\n\
             function nested(ports: {{ root: Ports }}) {{ ports.root.authority.inspect(); }}\n"
        );
        assert_eq!(
            calls_with(&source, false, &[], Some("INFERRED")),
            rows(&[
                ("resolve()", "ports.ts", "Port", ".inspect()", "L5"),
                ("resolve()", "ports.ts", "OtherPort", ".inspect()", "L6"),
                ("nested()", "ports.ts", "Port", ".inspect()", "L8"),
            ]),
            "{annotation}"
        );
    }
}

#[test]
fn direct_property_call_resolves_imported_pick_and_barrel() {
    for incremental in [false, true] {
        assert_eq!(
            calls_with(
                "import type { Dependencies } from './dependencies.js';\n\
                 import type { Port } from './other.js';\n\
                 export function routes(deps: Pick<Dependencies, 'arrival' | 'ready'>, decoy: Port) {\n\
                 \x20 return () => deps.arrival!.inspect();\n\
                 }\n",
                incremental,
                &[
                    ("api.ts", "export * from './ports.js';\n"),
                    (
                        "dependencies.ts",
                        "import type { Port } from './api.js';\n\
                         export type Dependencies = Readonly<{ ready: boolean; arrival?: Port }>;\n",
                    ),
                ],
                Some("INFERRED"),
            ),
            rows(&[("routes()", "ports.ts", "Port", ".inspect()", "L4")]),
            "incremental={incremental}"
        );
    }
}

#[test]
fn direct_property_call_does_not_guess_from_unknown_receiver() {
    assert_eq!(
        calls(
            "import type { OtherPort } from './ports';\n\
             type Ports = { authority: OtherPort; optional?: OtherPort };\n\
             type Identity<T> = T;\n\
             function inspect() {}\n\
             function untyped(ports) { ports.authority.inspect(); }\n\
             function missingType(ports: { authority: Port }) { ports.authority.inspect(); }\n\
             function missingMember(ports: Ports) { ports.authority._inspect(); }\n\
             function optional(ports: Ports) { ports.optional.inspect(); }\n\
             function computed(ports: Ports) { ports['authority'].inspect(); }\n\
             function missingHop(ports: { nested: Ports }) { ports.nested.unknown.inspect(); }\n\
             function missingKey(ports: Pick<Ports, 'optional'>) { ports.authority.inspect(); }\n\
             function shadowedPick<Pick>(ports: Pick<Ports, 'authority'>) { ports.authority.inspect(); }\n\
             function generic(ports: Identity<Ports>) { ports.authority.inspect(); }\n\
             function shadowedParameter(ports: Ports) {\n\
             \x20 return (ports) => ports.authority.inspect();\n\
             }\n",
            false
        ),
        BTreeSet::new()
    );
}

/// Graphify 0.9.126 (3f072acc, #5655): an optional property is followed
/// when the call or member access guarding it is optional.
#[test]
fn optional_property_calls_resolve_imported_dependencies_in_callbacks() {
    for incremental in [false, true] {
        let got = calls_with(
            "import type { Dependencies } from './dependencies.js';\n\
             export const makeRoutes = (deps: Pick<Dependencies, 'service' | 'config'>) => ({\n\
             \x20 service: async () => deps.service?.get(),\n\
             \x20 store: async () => deps.config?.store.get(),\n\
             });\n",
            incremental,
            &[
                ("service.ts", "export interface Service { get(): number }\n"),
                ("store.ts", "export interface Store { get(): number }\n"),
                (
                    "dependencies.ts",
                    "import type { Service } from './service.js';\n\
                     import type { Store } from './store.js';\n\
                     export type Dependencies = Readonly<{\n\
                     \x20 service?: Service;\n\
                     \x20 config?: Readonly<{ store: Store }>;\n\
                     }>;\n",
                ),
            ],
            Some("INFERRED"),
        );
        assert_eq!(
            got,
            rows(&[
                (".service()", "service.ts", "Service", ".get()", "L3"),
                (".store()", "store.ts", "Store", ".get()", "L4"),
            ]),
            "incremental {incremental}"
        );
    }
}

#[test]
fn optional_property_calls_require_a_guard_for_each_optional_hop() {
    let got = calls_with(
        "import type { Port, OtherPort } from './ports';\n\
         type Ports = Readonly<{\n\
         \x20 direct?: Port;\n\
         \x20 config?: Readonly<{ nested?: OtherPort }>;\n\
         \x20 ambiguous?: Port | OtherPort;\n\
         \x20 unknown?: unknown;\n\
         }>;\n\
         export function unguarded(ports: Ports) {\n\
         \x20 ports.direct.inspect?.();\n\
         \x20 ports.config?.nested.inspect();\n\
         \x20 ports.config.nested?.inspect();\n\
         \x20 (ports.config?.nested).inspect();\n\
         \x20 ports.ambiguous?.inspect();\n\
         \x20 ports.unknown?.inspect();\n\
         }\n\
         export const guarded = (ports: Ports) => ports.config?.nested?.inspect();\n\
         export const asserted = (ports: Ports) => ports.config?.nested!.inspect();\n",
        false,
        &[],
        Some("INFERRED"),
    );
    assert_eq!(
        got,
        rows(&[
            ("guarded()", "ports.ts", "OtherPort", ".inspect()", "L16"),
            ("asserted()", "ports.ts", "OtherPort", ".inspect()", "L17"),
        ])
    );
}
