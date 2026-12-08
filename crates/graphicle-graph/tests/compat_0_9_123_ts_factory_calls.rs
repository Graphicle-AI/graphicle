// Adapted from Graphify 0.9.123 (43d7cd17, #5593), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_factory_call_ownership.py
//! TypeScript factory calls stay on the definitions whose bodies make them:
//! function-valued local consts and the inline methods of a returned object
//! are callables of their own, owned by the factory.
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

fn run(files: &[PathBuf], root: &Path) -> Value {
    let result = extract(
        files,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        result["failed_sources"]
            .as_array()
            .is_none_or(|f| f.is_empty()),
        "{}",
        result["failed_sources"]
    );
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

fn edges<'a>(result: &'a Value, relations: &'a [&str]) -> impl Iterator<Item = &'a Value> + 'a {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(move |e| relations.contains(&e["relation"].as_str().unwrap_or("")))
}

fn base_name(v: &Value) -> String {
    let file = v.as_str().unwrap_or("");
    file.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

#[test]
fn returned_factory_methods_own_their_calls() {
    for suffix in [".ts", ".tsx"] {
        let (_dir, root) = tmp();
        let name = format!("factory{suffix}");
        let factory = root.join(&name);
        fs::write(
            &factory,
            "import { load as importedLoad } from './store';\n\
             function persist() {}\n\
             function initialize() {}\n\
             export function make() {\n\
             \x20 initialize();\n\
             \x20 const helper = () => persist();\n\
             \x20 const saveImpl = function () { helper(); };\n\
             \x20 return {\n\
             \x20   save: () => saveImpl(),\n\
             \x20   read() { return importedLoad(); },\n\
             \x20   reset: function () { helper(); },\n\
             \x20 };\n\
             }\n",
        )
        .unwrap();
        let store = root.join("store.ts");
        fs::write(&store, "export function load() { return 1; }\n").unwrap();
        let result = run(&[factory, store], &root);
        let nodes = nodes(&result);
        let label = |id: &Value| {
            nodes[id.as_str().unwrap()]["label"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let mut owned = BTreeSet::new();
        for edge in edges(&result, &["contains", "method"]) {
            if label(&edge["source"]) != "make()" {
                continue;
            }
            let member = &nodes[edge["target"].as_str().unwrap()];
            assert_eq!(base_name(&member["source_file"]), name);
            assert_eq!(edge["source_location"], member["source_location"]);
            owned.insert((
                edge["relation"].as_str().unwrap().to_string(),
                member["label"].as_str().unwrap().to_string(),
                member["source_location"].as_str().unwrap().to_string(),
            ));
        }
        let expected: BTreeSet<_> = [
            ("contains", "helper()", "L6"),
            ("contains", "saveImpl()", "L7"),
            ("method", ".save()", "L9"),
            ("method", ".read()", "L10"),
            ("method", ".reset()", "L11"),
        ]
        .into_iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
        assert_eq!(owned, expected, "{suffix}");
        let calls: BTreeSet<_> = edges(&result, &["calls"])
            .map(|e| (label(&e["source"]), label(&e["target"])))
            .collect();
        let expected: BTreeSet<_> = [
            ("make()", "initialize()"),
            ("helper()", "persist()"),
            ("saveImpl()", "helper()"),
            (".save()", "saveImpl()"),
            (".read()", "load()"),
            (".reset()", "helper()"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(calls, expected, "{suffix}");
    }
}

#[test]
fn factory_method_ids_and_local_bindings_follow_their_owners() {
    let (_dir, root) = tmp();
    let path = root.join("factory.ts");
    fs::write(
        &path,
        "function one() { return 1; }\n\
         function two() { return 2; }\n\
         const first = () => {\n\
         \x20 const helper = () => one();\n\
         \x20 return { save: () => helper(), masked(helper: () => number) { return helper(); } };\n\
         };\n\
         const second = () => {\n\
         \x20 const helper = () => two();\n\
         \x20 return { save: () => helper(), masked: (callback: () => number) => {\n\
         \x20   const helper = callback;\n\
         \x20   return helper();\n\
         \x20 } };\n\
         };\n\
         const concise = () => ({ save: () => one(), read() { return two(); } });\n\
         declare const helper: () => number;\n\
         function unrelated() { return helper(); }\n",
    )
    .unwrap();
    let result = run(&[path], &root);
    let labels: BTreeMap<String, String> = nodes(&result)
        .into_iter()
        .map(|(id, n)| (id, n["label"].as_str().unwrap().to_string()))
        .collect();
    let label = |id: &Value| labels[id.as_str().unwrap()].clone();
    let owners: BTreeMap<String, String> = edges(&result, &["contains", "method"])
        .filter(|e| ["first()", "second()", "concise()"].contains(&label(&e["source"]).as_str()))
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label(&e["source"]),
            )
        })
        .collect();
    let mut owned: Vec<_> = owners
        .iter()
        .map(|(node, owner)| (owner.clone(), labels[node].clone()))
        .collect();
    owned.sort();
    let expected: Vec<_> = [
        ("concise()", ".read()"),
        ("concise()", ".save()"),
        ("first()", ".masked()"),
        ("first()", ".save()"),
        ("first()", "helper()"),
        ("second()", ".masked()"),
        ("second()", ".save()"),
        ("second()", "helper()"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(owned, expected);
    let end = |id: &Value| (owners.get(id.as_str().unwrap()).cloned(), label(id));
    let calls: BTreeSet<_> = edges(&result, &["calls"])
        .map(|e| (end(&e["source"]), end(&e["target"])))
        .collect();
    let some = |s: &str| Some(s.to_string());
    let expected: BTreeSet<_> = [
        ((some("first()"), ".save()"), (some("first()"), "helper()")),
        ((some("first()"), "helper()"), (None, "one()")),
        (
            (some("second()"), ".save()"),
            (some("second()"), "helper()"),
        ),
        ((some("second()"), "helper()"), (None, "two()")),
        ((some("concise()"), ".save()"), (None, "one()")),
        ((some("concise()"), ".read()"), (None, "two()")),
    ]
    .into_iter()
    .map(|((a, b), (c, d))| ((a, b.to_string()), (c, d.to_string())))
    .collect();
    assert_eq!(calls, expected);
}

#[test]
fn returned_arrows_keep_the_factory_receiver() {
    let (_dir, root) = tmp();
    let path = root.join("factory.ts");
    fs::write(
        &path,
        "function make(this: { save(): number }) {\n\
         \x20 return {\n\
         \x20   save() { return 1; },\n\
         \x20   method() { return this.save(); },\n\
         \x20   arrow: () => this.save(),\n\
         \x20 };\n\
         }\n",
    )
    .unwrap();
    let result = run(&[path], &root);
    let labels: BTreeMap<String, String> = nodes(&result)
        .into_iter()
        .map(|(id, n)| (id, n["label"].as_str().unwrap().to_string()))
        .collect();
    let calls: BTreeSet<_> = edges(&result, &["calls"])
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
            )
        })
        .collect();
    let expected: BTreeSet<_> = [(".method()".to_string(), ".save()".to_string())].into();
    assert_eq!(calls, expected);
}
