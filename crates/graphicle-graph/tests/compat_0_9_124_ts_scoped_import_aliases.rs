// Adapted from Graphify 0.9.124 (974d09ee, #5614), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_factory_call_ownership.py
//! A call of an owned TypeScript callable through a scoped `const alias =
//! imported` binding reaches the one exported runtime function the import
//! names; any other local binding, rebinding, type-only path or ambiguity
//! leaves it unresolved.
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

fn write(root: &Path, sources: &[(&str, &str)]) -> Vec<PathBuf> {
    sources
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            fs::write(&path, text).unwrap();
            path
        })
        .collect()
}

/// A full extraction of `paths`, or the last path extracted against the
/// others' result as resolution context, with the context nodes appended.
fn run(paths: &[PathBuf], root: &Path, incremental: bool) -> Value {
    if !incremental {
        return extract(paths, &options(root)).unwrap();
    }
    let (last, rest) = paths.split_last().unwrap();
    let baseline = extract(rest, &options(root)).unwrap();
    let mut result = extract(
        std::slice::from_ref(last),
        &ExtractOptions {
            resolution_context_nodes: baseline["nodes"].as_array().unwrap().clone(),
            resolution_context_edges: baseline["edges"].as_array().unwrap().clone(),
            ..options(root)
        },
    )
    .unwrap();
    let base = baseline["nodes"].as_array().unwrap().clone();
    result["nodes"].as_array_mut().unwrap().extend(base);
    result
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

fn calls(result: &Value) -> Vec<&Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn base_name(v: &Value) -> String {
    text(v).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

#[test]
fn scoped_const_call_uses_imported_function() {
    for incremental in [false, true] {
        let (_dir, root) = tmp();
        let paths = write(
            &root,
            &[
                ("target.ts", "export function save() {}\n"),
                ("barrel.ts", "export { save as store } from './target';\n"),
                (
                    "factory.ts",
                    "import { store as save } from './barrel';\n\
                     export function factory() {\n\
                     \x20 const scope = () => { const alias = save; return alias(); };\n\
                     \x20 const control = () => save();\n\
                     \x20 return { scope, control, write() {\n\
                     \x20   if (true) {\n\
                     \x20     const writeSnapshot = save;\n\
                     \x20     return Promise.resolve().then(() => writeSnapshot());\n\
                     \x20   }\n\
                     \x20 } };\n\
                     }\n\
                     export function sibling() { return alias(); }\n\
                     export function legacy() { const ordinaryAlias = save; return ordinaryAlias(); }\n",
                ),
            ],
        );
        let result = run(&paths, &root, incremental);
        let nodes = nodes(&result);
        let got: BTreeSet<_> = calls(&result)
            .into_iter()
            .map(|e| {
                let source = &nodes[e["source"].as_str().unwrap()];
                let target = &nodes[e["target"].as_str().unwrap()];
                (
                    text(&source["label"]),
                    base_name(&target["source_file"]),
                    text(&target["label"]),
                    base_name(&e["source_file"]),
                    text(&e["source_location"]),
                    text(&e["confidence"]),
                )
            })
            .collect();
        let want: BTreeSet<_> = [
            ("scope()", "L3"),
            ("control()", "L4"),
            (".write()", "L8"),
            ("legacy()", "L13"),
        ]
        .into_iter()
        .map(|(caller, line)| {
            (
                caller.to_string(),
                "target.ts".to_string(),
                "save()".to_string(),
                "factory.ts".to_string(),
                line.to_string(),
                "EXTRACTED".to_string(),
            )
        })
        .collect();
        assert_eq!(got, want, "incremental={incremental}");
    }
}

#[test]
fn scoped_const_does_not_guess_at_local_bindings() {
    for body in [
        "return alias(); const alias = save;",
        "let alias = save; return alias();",
        "const alias = save; alias = callback; return alias();",
        "const alias = save; ({alias} = input); return alias();",
        "const alias = save; for (alias of input) {} return alias();",
        "const alias = save; const alias = callback; return alias();",
        "const save = callback; const alias = save; return alias();",
        "enum save { member } const alias = save; return alias();",
        "const alias = choose ? save : callback; return alias();",
        "const alias = save.bind(null); return alias();",
        "{ const alias = save; } { const alias = callback; return alias(); }",
        "const alias = save; return ((alias) => alias())(callback);",
    ] {
        let (_dir, root) = tmp();
        let caller = format!(
            "import {{ save }} from './target';\n\
             function alias() {{}}\n\
             export function factory(callback: () => void, choose: boolean, input: any) {{\n\
             \x20 const scope = () => {{ {body} }};\n\
             \x20 const control = () => alias();\n\
             \x20 return {{scope, control}};\n\
             }}\n"
        );
        let paths = write(
            &root,
            &[
                ("factory.ts", caller.as_str()),
                ("target.ts", "export function save() {}\n"),
            ],
        );
        let result = extract(&paths, &options(&root)).unwrap();
        let nodes = nodes(&result);
        let got: BTreeSet<_> = calls(&result)
            .into_iter()
            .map(|e| {
                (
                    text(&nodes[e["source"].as_str().unwrap()]["label"]),
                    text(&nodes[e["target"].as_str().unwrap()]["label"]),
                )
            })
            .collect();
        assert_eq!(
            got,
            BTreeSet::from([("control()".to_string(), "alias()".to_string())]),
            "{body}"
        );
    }
}

#[test]
fn scoped_const_requires_one_exported_callable() {
    for (import, barrel, target) in [
        (
            "import type { save }",
            "export * from './target';",
            "export function save() {}",
        ),
        (
            "import { type save }",
            "export * from './target';",
            "export function save() {}",
        ),
        (
            "import { save }",
            "export { type save } from './target';",
            "export function save() {}",
        ),
        (
            "import { save }",
            "export type * from './target';",
            "export function save() {}",
        ),
        (
            "import { save }",
            "export * from './target';",
            "export const save = { active: true };",
        ),
        (
            "import { save }",
            "export * from './target';",
            "function save() {}",
        ),
        (
            "import { save }",
            "export * from './target'; export * from './other';",
            "export function save() {}",
        ),
    ] {
        let (_dir, root) = tmp();
        let factory = format!(
            "{import} from './barrel';\n\
             export function factory() {{\n\
             \x20 const scope = () => {{ const alias = save; return alias(); }};\n\
             \x20 return {{ scope }};\n\
             }}\n"
        );
        let paths = write(
            &root,
            &[
                ("target.ts", target),
                ("other.ts", "export function save() {}\n"),
                ("barrel.ts", barrel),
                ("factory.ts", factory.as_str()),
            ],
        );
        let result = extract(&paths, &options(&root)).unwrap();
        assert!(
            calls(&result).is_empty(),
            "{import} | {barrel} | {target}: {:?}",
            calls(&result)
        );
    }
}

#[test]
fn scoped_const_uses_runtime_module_bindings() {
    for incremental in [false, true] {
        for (target, expected) in [
            (
                "import { save as remote } from './other';\n\
                 export function save() {}\n\
                 function unrelated() { const save = remote; }\n",
                Some("L2"),
            ),
            (
                "export function save() {}\nexport type save = string;\n",
                Some("L1"),
            ),
            (
                "import type { save } from './other';\nexport { save };\n",
                None,
            ),
        ] {
            let (_dir, root) = tmp();
            let paths = write(
                &root,
                &[
                    ("other.ts", "export function save() {}\n"),
                    ("target.ts", target),
                    (
                        "factory.ts",
                        "import { save } from './target';\n\
                         export function factory() {\n\
                         \x20 const prepare = () => { const persist = save; return persist(); };\n\
                         \x20 return { prepare };\n\
                         }\n",
                    ),
                ],
            );
            let result = run(&paths, &root, incremental);
            let nodes = nodes(&result);
            let got: BTreeSet<_> = calls(&result)
                .into_iter()
                .filter(|e| nodes[e["source"].as_str().unwrap()]["label"] == "prepare()")
                .map(|e| {
                    let target = &nodes[e["target"].as_str().unwrap()];
                    (
                        base_name(&target["source_file"]),
                        text(&target["source_location"]),
                        text(&e["source_location"]),
                    )
                })
                .collect();
            let want: BTreeSet<_> = expected
                .map(|loc| ("target.ts".to_string(), loc.to_string(), "L3".to_string()))
                .into_iter()
                .collect();
            assert_eq!(got, want, "incremental={incremental} {target}");
        }
    }
}
