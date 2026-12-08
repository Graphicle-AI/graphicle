// Adapted from Graphify 0.9.124 (0da66db2, #5612), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_typed_property_receivers.py
//! TypeScript calls through local object destructuring of a typed
//! parameter (`const { run, stop: finish } = owner; finish()`) resolve
//! to the parameter type's required, directly declared methods.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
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

type CallRow = (String, String, Option<String>, String, String);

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

fn none_owner(items: &[(&str, &str, &str, &str)]) -> BTreeSet<CallRow> {
    items
        .iter()
        .map(|(a, b, d, e)| {
            (
                a.to_string(),
                b.to_string(),
                None,
                d.to_string(),
                e.to_string(),
            )
        })
        .collect()
}

#[test]
fn destructured_typed_methods_resolve_in_their_lexical_callers() {
    for incremental in [false, true] {
        let calls = calls_with(
            "import type { ReadOwner } from './api.js';\n\
             function commitQueries() {}\n\
             export function retirement(owner: ReadOwner) {\n\
             \x20 const { commitQueries, retire: finish } = owner;\n\
             \x20 const schedule = () => commitQueries([]);\n\
             \x20 useLayoutEffect(schedule);\n\
             \x20 useEffect(() => { void finish(); });\n\
             \x20 return schedule;\n\
             }\n\
             function local(owner: LocalOwner) {\n\
             \x20 const { close } = owner;\n\
             \x20 close();\n\
             }\n\
             interface LocalOwner { close(): void }\n",
            incremental,
            &[
                (
                    "owner.ts",
                    "export type ReadOwner = Readonly<{ \
                     commitQueries(keys: readonly string[]): void; retire: () => Promise<void> }>;",
                ),
                ("api.ts", "export { ReadOwner } from './owner.js';"),
                (
                    "decoy.ts",
                    "export interface ReadOwner { commitQueries(): void; retire(): void }",
                ),
                (
                    "decoy.js",
                    "export class ReadOwner { commitQueries() {} retire() {} }",
                ),
            ],
            Some("INFERRED"),
        );
        assert_eq!(
            calls,
            rows(&[
                (
                    "schedule()",
                    "owner.ts",
                    "ReadOwner",
                    ".commitQueries()",
                    "L5"
                ),
                ("retirement()", "owner.ts", "ReadOwner", ".retire()", "L7"),
                ("local()", "caller.ts", "LocalOwner", ".close()", "L12"),
            ]),
            "incremental={incremental}"
        );
    }
}

#[test]
fn destructured_methods_resolve_across_merged_interface_blocks() {
    let owner = "export interface Owner {\n\
                 \x20 run(): void;\n\
                 \x20 overloaded(): void;\n\
                 \x20 repeated(): void;\n\
                 \x20 computed(): void;\n\
                 }\n\
                 export interface Owner {\n\
                 \x20 stop(): void;\n\
                 \x20 overloaded(value: boolean): void;\n\
                 \x20 \"repeated\"(value: boolean): void;\n\
                 \x20 [\"computed\"](value: boolean): void;\n\
                 \x20 [1](): void;\n\
                 \x20 optional?(): void;\n\
                 }\n";
    let caller = "export function configure(owner: Owner) {\n\
                  \x20 const { run, stop: finish, overloaded, repeated, computed, optional } = owner;\n\
                  \x20 run();\n\
                  \x20 finish();\n\
                  \x20 overloaded();\n\
                  \x20 repeated();\n\
                  \x20 computed();\n\
                  \x20 optional?.();\n\
                  }\n";
    for visibility in ["local", "imported", "unchanged-type"] {
        let decoy = (
            "decoy.ts",
            "export interface Owner { run(): void; stop(): void }",
        );
        let (source, extra, provider, line) = if visibility == "local" {
            (format!("{caller}{owner}"), vec![decoy], "caller.ts", 3)
        } else {
            (
                format!("import type {{ Owner }} from './api';\n{caller}"),
                vec![
                    decoy,
                    ("owner.ts", owner),
                    ("api.ts", "export { Owner } from './owner';"),
                ],
                "owner.ts",
                4,
            )
        };
        let calls = calls_with(
            &source,
            visibility == "unchanged-type",
            &extra,
            Some("INFERRED"),
        );
        let (l1, l2) = (format!("L{line}"), format!("L{}", line + 1));
        assert_eq!(
            calls,
            rows(&[
                ("configure()", provider, "Owner", ".run()", l1.as_str()),
                ("configure()", provider, "Owner", ".stop()", l2.as_str()),
            ]),
            "{visibility}"
        );
    }
}

#[test]
fn merged_destructured_methods_do_not_link_to_a_shadowing_interface() {
    let calls = calls_with(
        "interface Owner { run(): void }\n\
         { interface Owner { stop(): void } } interface Owner { stop(): void }\n\
         export function configure(owner: Owner) {\n\
         \x20 const { run, stop } = owner;\n\
         \x20 run();\n\
         \x20 stop();\n\
         }\n",
        false,
        &[],
        Some("INFERRED"),
    );
    // The graph id for stop() already belongs to the block-local declaration.
    assert_eq!(
        calls,
        rows(&[("configure()", "caller.ts", "Owner", ".run()", "L5")])
    );
}

#[test]
fn destructured_typed_methods_leave_unsupported_bindings_unlinked() {
    let calls = calls_with(
        "import type { ReadOwner as RenamedOwner } from './owner';\n\
         import { retire } from './decoy';\n\
         type ReadOwner = { retire(): void; optional?(): void; data: string };\n\
         function shadowed(owner: ReadOwner) {\n\
         \x20 const { retire } = owner;\n\
         \x20 function inside(retire: () => void) { retire(); }\n\
         \x20 { const retire = unknown; retire(); }\n\
         }\n\
         function shadowedReceiver(owner: ReadOwner) {\n\
         \x20 { const owner = unknown; const { retire } = owner; retire(); }\n\
         }\n\
         function beforeDeclaration(owner: ReadOwner) {\n\
         \x20 retire();\n\
         \x20 const { retire } = owner;\n\
         }\n\
         function reassigned(owner: ReadOwner) {\n\
         \x20 owner = unknown;\n\
         \x20 const { retire } = owner;\n\
         \x20 retire();\n\
         }\n\
         function reassignedAlias(owner: ReadOwner) {\n\
         \x20 const { retire } = owner;\n\
         \x20 retire = unknown;\n\
         \x20 retire();\n\
         }\n\
         function mutable(owner: ReadOwner) { let { retire } = owner; retire(); }\n\
         function defaulted(owner: ReadOwner) { const { retire = unknown } = owner; retire(); }\n\
         function computed(owner: ReadOwner) { const { ['retire']: retire } = owner; retire(); }\n\
         function rest(owner: ReadOwner) { const { ...retire } = owner; retire(); }\n\
         function optional(owner: ReadOwner) { const { optional } = owner; optional?.(); }\n\
         function data(owner: ReadOwner) { const { data } = owner; data(); }\n\
         function aliased(owner: RenamedOwner) { const { retire } = owner; retire(); }\n\
         function generic<ReadOwner>(owner: ReadOwner) { const { retire } = owner; retire(); }\n\
         function untyped(owner) { const { retire } = owner; retire(); }\n\
         function unresolved(owner: MissingOwner) { const { retire } = owner; retire(); }\n\
         function differentCapitalization(owner: ReadOwner) { const { Retire } = owner; Retire(); }\n\
         function constructor(owner: ReadOwner) { const { retire } = owner; new retire(); }\n\
         function loopWrite(owner: ReadOwner) {\n\
         \x20 for (owner of values) {}\n\
         \x20 const { retire } = owner;\n\
         \x20 retire();\n\
         }\n\
         function switchWrite(owner: ReadOwner) {\n\
         \x20 switch (key) { case 1: owner = unknown; }\n\
         \x20 const { retire } = owner;\n\
         \x20 retire();\n\
         }\n\
         function imported() { retire(); }\n\
         function ambiguous(owner: DuplicateOwner) { const { merge } = owner; merge(); }\n\
         interface DuplicateOwner { merge(): void }\n\
         interface DuplicateOwner { merge(value: boolean): void }\n\
         function optionalProperty(owner: OptionalOwner) { const { retire } = owner; retire?.(); }\n\
         type OptionalOwner = { retire?: () => void };\n\
         function accessor(owner: AccessorOwner) { const { getReady, setReady } = owner; getReady(); setReady(); }\n\
         interface AccessorOwner { get getReady(): boolean; set setReady(value: boolean) }\n\
         function annotatedBinding(owner: ReadOwner) {\n\
         \x20 const { retire }: { retire: unknown } = owner;\n\
         \x20 retire();\n\
         }\n",
        false,
        &[
            ("owner.ts", "export interface ReadOwner { retire(): void }"),
            ("decoy.ts", "export function retire() {}"),
        ],
        None,
    );
    assert_eq!(
        calls,
        none_owner(&[("imported()", "decoy.ts", "retire()", "L48")])
    );
}

#[test]
fn destructured_typed_method_stays_unlinked_after_receiver_write() {
    for write in [
        "for (var owner of [replacement]) {}",
        "for (var { replacement: owner } of [{ replacement }]) {}",
        "{ owner = replacement; }",
        "{ (owner as Owner) = replacement; }",
        "{ (owner as Owner).run = replacement.run; }",
        "{ (<Owner>owner).run = replacement.run; }",
        "{ owner!.run = replacement.run; }",
        "{ (owner satisfies Owner).run = replacement.run; }",
    ] {
        let calls = calls_with(
            &format!(
                "interface Owner {{ run(): void }}\n\
                 function invoke(owner: Owner, replacement: Owner) {{\n\
                 \x20 {write}\n\
                 \x20 const {{ run }} = owner;\n\
                 \x20 run();\n\
                 }}\n"
            ),
            false,
            &[],
            None,
        );
        assert_eq!(calls, BTreeSet::new(), "{write}");
    }
}

#[test]
fn shadowed_loop_writes_preserve_destructured_typed_method() {
    let calls = calls_with(
        "interface Owner { run(): void }\n\
         function invoke(owner: Owner, replacement: Owner) {\n\
         \x20 for (let owner of [replacement]) { owner = replacement; }\n\
         \x20 for (const owner of [replacement]) {}\n\
         \x20 function nested() { for (var owner of [replacement]) {} }\n\
         \x20 const { run } = owner;\n\
         \x20 run();\n\
         }\n",
        false,
        &[],
        Some("INFERRED"),
    );
    assert_eq!(
        calls,
        rows(&[("invoke()", "caller.ts", "Owner", ".run()", "L7")])
    );
}

fn run_cli(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

/// (target label, confidence, call line) of `configure()`'s calls into
/// owner.ts in the saved graph.
fn configure_calls(project: &Path) -> BTreeSet<(String, String, String)> {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect::<BTreeMap<_, _>>();
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| {
            let source = nodes.get(e["source"].as_str()?)?;
            let target = nodes.get(e["target"].as_str()?)?;
            (label(source) == "configure()" && base_name(target) == "owner.ts").then(|| {
                (
                    label(target),
                    e["confidence"].as_str().unwrap_or("").to_string(),
                    e["source_location"].as_str().unwrap_or("").to_string(),
                )
            })
        })
        .collect()
}

#[test]
fn changed_destructured_callers_reuse_saved_type_facts() {
    let owners = [
        "export type Owner = { run(): void; stop(): void };\n",
        "export interface Owner { run(): void }\nexport interface Owner { stop(): void }\n",
    ];
    for command in ["extract", "update"] {
        for owner in owners {
            let (_dir, root) = tmp();
            fs::write(root.join("owner.ts"), owner).unwrap();
            fs::write(root.join("api.ts"), "export { Owner } from './owner';\n").unwrap();
            let write_caller = |member: &str| {
                fs::write(
                    root.join("caller.ts"),
                    format!(
                        "import type {{ Owner }} from './api';\n\
                         export function configure(owner: Owner) {{\n\
                         \x20 const {{ {member}: invoke }} = owner;\n\
                         \x20 return () => invoke();\n\
                         }}\n"
                    ),
                )
                .unwrap();
            };
            let row = |m: &str| {
                BTreeSet::from([(m.to_string(), "INFERRED".to_string(), "L4".to_string())])
            };
            write_caller("run");
            run_cli(&root, "extract");
            assert_eq!(configure_calls(&root), row(".run()"), "{command} {owner}");
            write_caller("stop");
            run_cli(&root, command);
            assert_eq!(configure_calls(&root), row(".stop()"), "{command} {owner}");
        }
    }
}
