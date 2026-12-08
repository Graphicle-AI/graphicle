// Adapted from Graphify 0.9.110, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_java_nested_type_identity.py,
// tests/test_nested_type_owners.py, tests/test_qualified_type_competition.py,
// tests/test_kotlin_java_call_edges_4935.py, tests/test_csharp_overloads.py,
// tests/test_csharp_extension_keyword_types.py, tests/test_ts_namespace.py
//! Nested type identity (#5185): a nested declaration's id names its
//! enclosing owners, so same-named nested types in different owners stay
//! distinct, and a qualified receiver (`Item.Builder`, `alpha.Item.Builder`,
//! `global::Left.Builder`, `Left.Builder()`) binds the type it names even
//! when an unrelated same-named type exists.
use graphicle::api::{ExtractOptions, extract};
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        write(&self.root, rel, text)
    }
    /// `_extract`: write the files, extract them (in reverse order when
    /// asked) and check that nothing failed or was skipped.
    fn extract(&self, files: &[(&str, &str)], reverse: bool) -> Value {
        let mut paths: Vec<PathBuf> = files.iter().map(|(n, t)| self.write(n, t)).collect();
        if reverse {
            paths.reverse();
        }
        extract_at(&self.root, &paths)
    }
}

fn write(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, text).unwrap();
    path
}

fn extract_at(root: &Path, paths: &[PathBuf]) -> Value {
    let result = extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    for key in ["failed_sources", "skipped_sources"] {
        if let Some(list) = result.get(key).and_then(Value::as_array) {
            assert!(list.is_empty(), "{key}: {list:?}");
        }
    }
    result
}

fn edges(result: &Value) -> &Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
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

fn label(n: Option<&Value>) -> &str {
    n.and_then(|n| n["label"].as_str()).unwrap_or("")
}

/// `_targets`: the `.setEnabled()` nodes the method labelled `caller` calls,
/// in edge order.
fn targets(result: &Value, caller: &str) -> Vec<Value> {
    let nodes = nodes(result);
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter(|e| label(nodes.get(e["source"].as_str().unwrap())) == caller)
        .filter_map(|e| nodes.get(e["target"].as_str().unwrap()))
        .filter(|n| n["label"] == ".setEnabled()")
        .cloned()
        .collect()
}

fn sources(nodes: &[Value]) -> Vec<String> {
    nodes
        .iter()
        .map(|n| n["source_file"].as_str().unwrap().to_string())
        .collect()
}

fn ids(nodes: &[Value]) -> Vec<String> {
    nodes
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect()
}

/// `_type`: a class holding a static nested `Builder`.
fn java_type(name: &str) -> String {
    format!(
        "class {name} {{ public static class Builder {{ public Builder size(int n) {{ return this; }} public Builder setEnabled(boolean x) {{ return this; }} }} }}"
    )
}

/// The `_java_type.path` of the owner of every `.setEnabled()` that `.run()`
/// calls.
fn java_owner_paths(result: &Value) -> Vec<String> {
    let nodes = nodes(result);
    let targets = ids(&targets(result, ".run()"))
        .into_iter()
        .collect::<BTreeSet<_>>();
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "method" && targets.contains(e["target"].as_str().unwrap()))
        .map(|e| {
            nodes[e["source"].as_str().unwrap()]["_java_type"]["path"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

// test_java_nested_type_identity.py

#[test]
fn nested_declarations_keep_owners_in_one_file() {
    for reverse in [false, true] {
        let mut declarations = vec![java_type("Other"), java_type("Item")];
        if reverse {
            declarations.reverse();
        }
        declarations
            .push("class Loader { void run() { new Item.Builder().setEnabled(true); } }".into());
        let source = declarations.join("\n");
        let result = Fixture::new().extract(&[("Types.java", source.as_str())], false);
        let setters = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["label"] == ".setEnabled()")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(setters.len(), 2);
        let expected = if reverse { "L1" } else { "L2" };
        let lines = targets(&result, ".run()")
            .iter()
            .map(|n| n["source_location"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(lines, vec![expected.to_string()], "reverse={reverse}");
        assert_eq!(ids(&setters).into_iter().collect::<BTreeSet<_>>().len(), 2);
    }
}

#[test]
fn qualified_nested_receiver_with_competing_type() {
    for expression in [
        "Item.Builder b = new Item.Builder(); b.setEnabled(true);",
        "new Item.Builder().size(1).setEnabled(true);",
        "((Item.Builder)new Item.Builder()).setEnabled(true);",
        "Factory.create().size(1).setEnabled(true);",
    ] {
        let fx = Fixture::new();
        let loader = format!("class Loader {{ void run() {{ {expression} }} }}");
        let files = [
            ("Item.java", java_type("Item")),
            ("Other.java", java_type("Other")),
            (
                "Factory.java",
                "class Factory { static Item.Builder create() { return new Item.Builder(); } }"
                    .into(),
            ),
            ("Loader.java", loader),
        ];
        let files = files
            .iter()
            .map(|(n, t)| (*n, t.as_str()))
            .collect::<Vec<_>>();
        for reverse in [false, true] {
            let result = fx.extract(&files, reverse);
            assert_eq!(
                sources(&targets(&result, ".run()")),
                vec!["Item.java"],
                "{expression} reverse={reverse}"
            );
        }
    }
}

fn packaged(package: &str, name: &str) -> String {
    format!(
        "package {package}; {}",
        java_type(name).replacen(&format!("class {name}"), &format!("public class {name}"), 1)
    )
}

#[test]
fn nested_receiver_uses_package_and_explicit_import() {
    for (import, receiver) in [
        ("", "alpha.Item.Builder"),
        ("import alpha.Item;", "Item.Builder"),
        ("import alpha.Item.Builder;", "Builder"),
    ] {
        let alpha = packaged("alpha", "Item");
        let beta = packaged("beta", "Item");
        let loader = format!(
            "{import} class Loader {{ void run() {{ new {receiver}().size(1).setEnabled(true); }} }}"
        );
        let result = Fixture::new().extract(
            &[
                ("alpha/Item.java", alpha.as_str()),
                ("beta/Item.java", beta.as_str()),
                ("Loader.java", loader.as_str()),
            ],
            false,
        );
        let found = targets(&result, ".run()");
        assert_eq!(found.len(), 1, "{receiver}: {found:?}");
        assert!(
            ids(&found)[0].starts_with("alpha_"),
            "{receiver}: {found:?}"
        );
    }
}

#[test]
fn top_level_package_receivers_do_not_lose_qualification() {
    for (import, receiver) in [("", "alpha.Builder"), ("import alpha.Builder;", "Builder")] {
        let builder = |package: &str| {
            format!(
                "package {package}; public class Builder {{ public void setEnabled(boolean x) {{}} }}"
            )
        };
        let (alpha, beta) = (builder("alpha"), builder("beta"));
        let loader = format!(
            "{import} class Loader {{ void run() {{ new {receiver}().setEnabled(true); }} }}"
        );
        let result = Fixture::new().extract(
            &[
                ("alpha/Builder.java", alpha.as_str()),
                ("beta/Builder.java", beta.as_str()),
                ("Loader.java", loader.as_str()),
            ],
            false,
        );
        let found = targets(&result, ".run()");
        assert_eq!(found.len(), 1, "{receiver}: {found:?}");
        assert!(
            ids(&found)[0].starts_with("alpha_"),
            "{receiver}: {found:?}"
        );
    }
}

#[test]
fn unknown_qualified_type_does_not_bind_same_named_local() {
    let item = java_type("Item");
    let result = Fixture::new().extract(
        &[
            ("Item.java", item.as_str()),
            (
                "Loader.java",
                "import external.Item; class Loader { void run() { new Item.Builder().setEnabled(true); } }",
            ),
        ],
        false,
    );
    assert!(targets(&result, ".run()").is_empty());
}

#[test]
fn unqualified_ambiguous_receiver_stays_unlinked() {
    let (item, other) = (java_type("Item"), java_type("Other"));
    let result = Fixture::new().extract(
        &[
            ("Item.java", item.as_str()),
            ("Other.java", other.as_str()),
            (
                "Loader.java",
                "class Loader { void run(Builder b) { b.setEnabled(true); } }",
            ),
        ],
        false,
    );
    assert!(targets(&result, ".run()").is_empty());
}

#[test]
fn deep_and_generic_nested_receivers() {
    for receiver in ["Item.Group.Builder", "Item.Builder<String>"] {
        let body = if receiver.contains("Group") {
            "static class Group { public static class Builder { public void setEnabled(boolean x) {} } }"
        } else {
            "public static class Builder<T> { public void setEnabled(boolean x) {} }"
        };
        let item = format!("class Item {{ {body} }}");
        let other = format!("class Other {{ {body} }}");
        let loader =
            format!("class Loader {{ void run() {{ new {receiver}().setEnabled(true); }} }}");
        let result = Fixture::new().extract(
            &[
                ("Item.java", item.as_str()),
                ("Other.java", other.as_str()),
                ("Loader.java", loader.as_str()),
            ],
            false,
        );
        assert_eq!(
            sources(&targets(&result, ".run()")),
            vec!["Item.java"],
            "{receiver}"
        );
    }
}

#[test]
fn nested_field_tables_bind_the_correct_owner() {
    let result = Fixture::new().extract(
        &[(
            "Types.java",
            "class Item { static class Builder { Target value; void run() { value.setEnabled(true); } } }\nclass Other { static class Builder { Decoy value; } }\nclass Target { void setEnabled(boolean x) {} }\nclass Decoy { void setEnabled(boolean x) {} }\n",
        )],
        false,
    );
    let found = targets(&result, ".run()");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(ids(&found)[0].contains("_target_setenabled"), "{found:?}");
}

fn rebuild(root: &Path, changed: Option<Vec<PathBuf>>, force: bool) {
    let result = watch::rebuild(
        root,
        &RebuildOptions {
            changed_paths: changed,
            acquire_lock: false,
            no_cluster: true,
            force,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.success);
}

fn graph(root: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap()).unwrap()
}

#[test]
fn qualified_calls_match_full_build_after_incremental_addition() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (inc, full) = (base.join("inc"), base.join("full"));
    let item = java_type("Item");
    let loader = "class Loader { void run() { new Item.Builder().size(1).setEnabled(true); } }";
    for root in [&inc, &full] {
        write(root, "Item.java", &item);
        write(root, "Loader.java", loader);
    }
    rebuild(&inc, None, true);
    for root in [&inc, &full] {
        write(root, "Other.java", &java_type("Other"));
    }
    rebuild(&inc, Some(vec![inc.join("Other.java")]), false);
    rebuild(&full, None, true);
    let ids_of = |root: &Path| ids(&targets(&graph(root), ".run()"));
    assert_eq!(ids_of(&inc), ids_of(&full));
    assert_eq!(ids_of(&full).len(), 1);
    let caller = inc.join("Loader.java");
    let text = fs::read_to_string(&caller).unwrap();
    fs::write(&caller, format!("{text}\n// changed\n")).unwrap();
    rebuild(&inc, Some(vec![caller]), false);
    assert_eq!(ids_of(&inc), ids_of(&full));
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn cached_nested_identities_survive_checkout_relocation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (item, other) = (java_type("Item"), java_type("Other"));
    let files = [
        ("Item.java", item.as_str()),
        ("Other.java", other.as_str()),
        (
            "Loader.java",
            "class Loader { void run() { Item.Builder b = new Item.Builder(); b.setEnabled(true); } }",
        ),
    ];
    let original = base.join("original");
    let paths = files
        .iter()
        .map(|(n, t)| write(&original, n, t))
        .collect::<Vec<_>>();
    let first = extract_at(&original, &paths);
    let relocated = base.join("relocated");
    copy_tree(&original, &relocated);
    let mut paths = files
        .iter()
        .map(|(n, _)| relocated.join(n))
        .collect::<Vec<_>>();
    paths.reverse();
    let warm = extract_at(&relocated, &paths);
    let (a, b) = (targets(&first, ".run()"), targets(&warm, ".run()"));
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    assert_eq!(ids(&a), ids(&b));
}

#[test]
fn inherited_nested_type_resolves_through_imported_superclass() {
    for body in [
        "void run(Builder b) { b.setEnabled(true); }",
        "void run() { new Builder().setEnabled(true); }",
    ] {
        let child =
            format!("package app; import lib.Parent; class Child extends Parent {{ {body} }}");
        let result = Fixture::new().extract(
            &[
                (
                    "lib/Parent.java",
                    "package lib; public class Parent { public static class Builder { public void setEnabled(boolean v) {} } }",
                ),
                (
                    "lib/Other.java",
                    "package lib; public class Other { public static class Builder { public void setEnabled(boolean v) {} } }",
                ),
                ("app/Child.java", child.as_str()),
            ],
            false,
        );
        assert_eq!(
            sources(&targets(&result, ".run()")),
            vec!["lib/Parent.java"],
            "{body}"
        );
    }
}

#[test]
fn ambiguous_inherited_nested_types_stay_unlinked() {
    let result = Fixture::new().extract(
        &[
            (
                "lib/First.java",
                "package lib; public interface First { class Builder { public void setEnabled(boolean v) {} } }",
            ),
            (
                "lib/Second.java",
                "package lib; public interface Second { class Builder { public void setEnabled(boolean v) {} } }",
            ),
            (
                "app/Child.java",
                "package app; import lib.First; import lib.Second; class Child implements First, Second { void run(Builder b) { b.setEnabled(true); } }",
            ),
        ],
        false,
    );
    assert!(targets(&result, ".run()").is_empty());
}

#[test]
fn qualified_nested_type_binds_lexical_prefix() {
    for (bases, expected) in [
        ("extends Parent", vec!["Parent.java"]),
        ("", vec![]),
        ("implements First, Second", vec![]),
    ] {
        let fx = Fixture::new();
        let (parent, item) = (java_type("Parent"), java_type("Item"));
        let first = java_type("First").replacen("class First", "interface First", 1);
        let second = java_type("Second").replacen("class Second", "interface Second", 1);
        let caller = format!(
            "class Caller {{ static class Item {bases} {{}} void run(Item.Builder b) {{ b.setEnabled(true); }} }}"
        );
        let files = [
            ("Parent.java", parent.as_str()),
            ("Item.java", item.as_str()),
            ("First.java", first.as_str()),
            ("Second.java", second.as_str()),
            ("Caller.java", caller.as_str()),
        ];
        for reverse in [false, true] {
            let result = fx.extract(&files, reverse);
            assert_eq!(
                sources(&targets(&result, ".run()")),
                expected,
                "{bases:?} reverse={reverse}"
            );
        }
    }
}

#[test]
fn inherited_field_type_uses_declaring_import() {
    for (field, expression) in [
        ("protected Builder builder;", "builder.setEnabled(true);"),
        (
            "protected Builder builder;",
            "this.builder.setEnabled(true);",
        ),
        (
            "public static Builder BUILDER;",
            "Child.BUILDER.setEnabled(true);",
        ),
        (
            "public static Builder BUILDER;",
            "Child.BUILDER.size(1).setEnabled(true);",
        ),
    ] {
        let fx = Fixture::new();
        let types = packaged("lib", "Types");
        let parent =
            format!("package base; import lib.Types.Builder; public class Parent {{ {field} }}");
        let child = format!(
            "package app; import base.Parent; class Child extends Parent {{ void run() {{ {expression} }} }}"
        );
        let files = [
            ("lib/Types.java", types.as_str()),
            ("base/Parent.java", parent.as_str()),
            ("app/Child.java", child.as_str()),
        ];
        for reverse in [false, true] {
            let result = fx.extract(&files, reverse);
            assert_eq!(
                sources(&targets(&result, ".run()")),
                vec!["lib/Types.java"],
                "{expression} reverse={reverse}"
            );
        }
    }
}

/// `_type(name)[:-1]`: the class text without its closing brace.
fn open_type(name: &str) -> String {
    let mut text = java_type(name);
    text.pop();
    text
}

#[test]
fn inherited_field_type_ignores_subclass_type_shadow() {
    for (field, expression) in [
        ("protected Builder value;", "value.setEnabled(true);"),
        ("protected Builder value;", "this.value.setEnabled(true);"),
        (
            "protected Builder value;",
            "value.size(1).setEnabled(true);",
        ),
        (
            "protected Builder value;",
            "this.value.size(1).setEnabled(true);",
        ),
        (
            "public static Builder VALUE;",
            "Child.VALUE.setEnabled(true);",
        ),
    ] {
        for same_file in [false, true] {
            let fx = Fixture::new();
            let parent = format!("{}{field}}}", open_type("Parent"));
            let child = format!(
                "{}void run() {{ {expression} }} }}",
                open_type("Child").replacen("class Child", "class Child extends Parent", 1)
            );
            let joined = format!("{parent}\n{child}");
            let files: Vec<(&str, &str)> = if same_file {
                vec![("Types.java", joined.as_str())]
            } else {
                vec![
                    ("Parent.java", parent.as_str()),
                    ("Child.java", child.as_str()),
                ]
            };
            for reverse in [false, true] {
                let result = fx.extract(&files, reverse);
                assert_eq!(
                    java_owner_paths(&result),
                    vec!["Parent.Builder"],
                    "{expression} same_file={same_file} reverse={reverse}"
                );
            }
        }
    }
}

#[test]
fn local_receiver_keeps_its_context_when_it_shadows_inherited_field() {
    for body in [
        "void run(Builder value) { value.setEnabled(true); }",
        "void run() { Builder value = new Builder(); value.setEnabled(true); }",
    ] {
        let source = format!(
            "{}protected Builder value; }}\n{}{body}}}",
            open_type("Parent"),
            open_type("Child").replacen("class Child", "class Child extends Parent", 1)
        );
        let result = Fixture::new().extract(&[("Types.java", source.as_str())], false);
        assert_eq!(java_owner_paths(&result), vec!["Child.Builder"], "{body}");
    }
}

#[test]
fn overload_bindings_do_not_become_field_receivers() {
    for other in [
        "void run(Service Service) {}",
        "void run(int n) { Service Service = new Service(); }",
    ] {
        for reverse_declarations in [false, true] {
            let mut methods = vec![other, "void run() { Service.setEnabled(true); }"];
            if reverse_declarations {
                methods.reverse();
            }
            let fx = Fixture::new();
            let caller = format!("class Caller {{ {} }}", methods.join(" "));
            let files = [
                (
                    "Service.java",
                    "class Service { static void setEnabled(boolean v) {} }",
                ),
                ("Caller.java", caller.as_str()),
            ];
            for reverse in [false, true] {
                let result = fx.extract(&files, reverse);
                assert_eq!(
                    sources(&targets(&result, ".run()")),
                    vec!["Service.java"],
                    "{other} {reverse_declarations} reverse={reverse}"
                );
            }
        }
    }
}

// test_kotlin_java_call_edges_4935.py

#[test]
fn same_named_classes_need_explicit_import_to_disambiguate() {
    for imported in [false, true] {
        let caller = format!(
            "package app\n{}class Caller {{ fun go() {{ Dup.ping() }} }}\n",
            if imported { "import a.Dup\n" } else { "" }
        );
        let result = Fixture::new().extract(
            &[
                (
                    "a/Dup.java",
                    "package a;\npublic class Dup { public static void ping() {} }\n",
                ),
                (
                    "b/Dup.java",
                    "package b;\npublic class Dup { public static void ping() {} }\n",
                ),
                ("app/Caller.kt", caller.as_str()),
            ],
            false,
        );
        let nodes = nodes(&result);
        let found = edges(&result)
            .iter()
            .filter(|e| {
                e["relation"] == "calls"
                    && label(nodes.get(e["source"].as_str().unwrap())) == ".go()"
            })
            .map(|e| e["target"].as_str().unwrap().to_string())
            .collect::<BTreeSet<_>>();
        let expected = nodes
            .values()
            .filter(|n| imported && n["label"] == ".ping()" && n["source_file"] == "a/Dup.java")
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(found, expected, "imported={imported}");
    }
}

// test_nested_type_owners.py

const OWNER_CASES: [(&str, &str); 7] = [
    (
        "java",
        "class OWNER {\n static class Builder {\n void setEnabled(boolean v) {}\n }\n}\n",
    ),
    (
        "cs",
        "class OWNER {\n public class Builder {\n public void setEnabled(bool v) {}\n }\n}\n",
    ),
    (
        "cpp",
        "struct OWNER {\n struct Builder {\n void setEnabled(bool v) {}\n };\n};\n",
    ),
    (
        "kt",
        "class OWNER {\n class Builder {\n fun setEnabled(v: Boolean) {}\n }\n}\n",
    ),
    (
        "scala",
        "class OWNER {\n class Builder {\n def setEnabled(v: Boolean): Unit = {}\n }\n}\n",
    ),
    (
        "swift",
        "class OWNER {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "ts",
        "namespace OWNER {\n export class Builder {\n setEnabled(v: boolean): void {}\n }\n}\n",
    ),
];

#[test]
fn same_named_nested_types_preserve_both_owners() {
    for (suffix, template) in OWNER_CASES {
        for reverse in [false, true] {
            let fx = Fixture::new();
            let mut owners = vec!["Left", "Right"];
            if reverse {
                owners.reverse();
            }
            let text = owners
                .iter()
                .map(|o| template.replace("OWNER", o))
                .collect::<String>();
            let path = fx.write(&format!("Types.{suffix}"), &text);
            let mut previous: Option<BTreeSet<String>> = None;
            for _ in 0..2 {
                let result = extract_at(&fx.root, std::slice::from_ref(&path));
                let all = result["nodes"].as_array().unwrap();
                let with_label = |l: &str| {
                    all.iter()
                        .filter(|n| {
                            n["source_file"].as_str().is_some_and(|s| !s.is_empty())
                                && n["label"] == l
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                };
                let builders = with_label("Builder");
                let methods = with_label(".setEnabled()");
                let set = |v: &[Value], k: &str| {
                    v.iter()
                        .map(|n| n[k].as_str().unwrap_or("").to_string())
                        .collect::<BTreeSet<_>>()
                };
                assert_eq!(set(&builders, "id").len(), 2, "{suffix} {builders:?}");
                assert_eq!(set(&methods, "id").len(), 2, "{suffix} {methods:?}");
                assert_eq!(set(&builders, "source_location").len(), 2, "{suffix}");
                assert_eq!(set(&methods, "source_location").len(), 2, "{suffix}");
                let method_ids = set(&methods, "id");
                let member_edges = edges(&result)
                    .iter()
                    .filter(|e| {
                        e["relation"] == "method"
                            && method_ids.contains(e["target"].as_str().unwrap())
                    })
                    .map(|e| {
                        (
                            e["source"].as_str().unwrap().to_string(),
                            e["target"].as_str().unwrap().to_string(),
                        )
                    })
                    .collect::<BTreeSet<_>>();
                assert_eq!(
                    member_edges
                        .iter()
                        .map(|(s, _)| s.clone())
                        .collect::<BTreeSet<_>>(),
                    set(&builders, "id"),
                    "{suffix}"
                );
                assert_eq!(member_edges.len(), 2, "{suffix}");
                if suffix != "ts" {
                    let outer = all
                        .iter()
                        .filter(|n| owners.iter().any(|o| n["label"] == *o))
                        .map(|n| n["id"].as_str().unwrap().to_string())
                        .collect::<BTreeSet<_>>();
                    let builder_ids = set(&builders, "id");
                    let ownership = edges(&result)
                        .iter()
                        .filter(|e| {
                            e["relation"] == "contains"
                                && outer.contains(e["source"].as_str().unwrap())
                                && builder_ids.contains(e["target"].as_str().unwrap())
                        })
                        .map(|e| {
                            (
                                e["source"].as_str().unwrap().to_string(),
                                e["target"].as_str().unwrap().to_string(),
                            )
                        })
                        .collect::<BTreeSet<_>>();
                    assert_eq!(ownership.len(), 2, "{suffix}");
                    assert_eq!(
                        ownership
                            .iter()
                            .map(|(_, t)| t.clone())
                            .collect::<BTreeSet<_>>()
                            .len(),
                        2,
                        "{suffix}"
                    );
                }
                let mut now = set(&builders, "id");
                now.extend(method_ids);
                if let Some(prev) = &previous {
                    assert_eq!(&now, prev, "{suffix}");
                }
                previous = Some(now);
            }
        }
    }
}

#[test]
fn nested_csharp_case_and_underscore_members_remain_distinct() {
    let result = Fixture::new().extract(
        &[(
            "Types.cs",
            "class Outer { class Builder { void Put() {} void _Put() {} } }\n",
        )],
        false,
    );
    let members = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == ".Put()" || n["label"] == "._Put()")
        .collect::<Vec<_>>();
    let ids = members
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), 2);
    let labels = members
        .iter()
        .map(|n| n["label"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(labels, BTreeSet::from([".Put()", "._Put()"]));
}

// test_qualified_type_competition.py

/// `(name, suffix, target, caller, competitor)`.
const COMPETITION: [(&str, &str, &str, &str, &str); 14] = [
    (
        "csharp-nested",
        "cs",
        "public class Left { public class Builder { public void setEnabled(bool v) {} } }\n",
        "public class Caller { public void run(Left.Builder b) { b.setEnabled(true); } }\n",
        "public class Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "csharp-namespace",
        "cs",
        "namespace Left { public class Builder { public void setEnabled(bool v) {} } }\n",
        "public class Caller { public void run(Left.Builder b) { b.setEnabled(true); } }\n",
        "namespace Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "csharp-global-nested",
        "cs",
        "public class Left { public class Builder { public void setEnabled(bool v) {} } }\n",
        "public class Caller { public void run(global::Left.Builder b) { b.setEnabled(true); } }\n",
        "public class Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "csharp-inherited-nested",
        "cs",
        "public class Parent { public class Builder { public void setEnabled(bool v) {} } }\npublic class Child : Parent {}\n",
        "public class Caller { public void run(Child.Builder b) { b.setEnabled(true); } }\n",
        "public class Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "csharp-global-inherited-nested",
        "cs",
        "public class Parent { public class Builder { public void setEnabled(bool v) {} } }\npublic class Child : Parent {}\n",
        "public class Caller { public void run(global::Child.Builder b) { b.setEnabled(true); } }\n",
        "public class Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "csharp-using-control",
        "cs",
        "namespace Left { public class Builder { public void setEnabled(bool v) {} } }\n",
        "using Left;\npublic class Caller { public void run(Builder b) { b.setEnabled(true); } }\n",
        "namespace Right { public class Builder { public void setEnabled(bool v) {} } }\n",
    ),
    (
        "kotlin-imported-object",
        "kt",
        "package left\nobject Builder {\n fun setEnabled(v: Boolean) {}\n}\n",
        "import left.Builder\nclass Caller {\n fun run() { Builder.setEnabled(true) }\n}\n",
        "package right\nobject Builder {\n fun setEnabled(v: Boolean) {}\n}\n",
    ),
    (
        "swift-static",
        "swift",
        "class Builder {\n static func setEnabled(_ v: Bool) {}\n}\n",
        "class Caller {\n func run() { Builder.setEnabled(true) }\n}\n",
        "class Right {\n class Builder {\n static func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "swift-qualified-static",
        "swift",
        "class Left {\n class Builder {\n static func setEnabled(_ v: Bool) {}\n }\n}\n",
        "class Caller {\n func run() { Left.Builder.setEnabled(true) }\n}\n",
        "class Right {\n class Builder {\n static func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "swift-qualified-parameter",
        "swift",
        "class Left {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
        "class Caller {\n func run(_ b: Left.Builder) { b.setEnabled(true) }\n}\n",
        "class Right {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "swift-qualified-constructor",
        "swift",
        "class Left {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
        "class Caller {\n func run() {\n let b = Left.Builder()\n b.setEnabled(true)\n }\n}\n",
        "class Right {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "swift-deep-qualified-constructor",
        "swift",
        "class Left {\n class Group {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n }\n}\n",
        "class Caller {\n func run() {\n let b = Left.Group.Builder()\n b.setEnabled(true)\n }\n}\n",
        "class Right {\n class Builder {\n func setEnabled(_ v: Bool) {}\n }\n}\n",
    ),
    (
        "cpp-qualified-control",
        "hpp",
        "struct Left { struct Builder { void setEnabled(bool v) {} }; };\n",
        "#include \"Left.hpp\"\nvoid run(Left::Builder& b) { b.setEnabled(true); }\n",
        "struct Right { struct Builder { void setEnabled(bool v) {} }; };\n",
    ),
    (
        "typescript-imported-control",
        "ts",
        "export class Builder { setEnabled(v: boolean): void {} }\n",
        "import { Builder } from \"./Left\";\nexport function run(b: Builder): void { b.setEnabled(true); }\n",
        "export class Builder { setEnabled(v: boolean): void {} }\n",
    ),
];

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[test]
fn competing_type_preserves_explicit_receiver() {
    for (name, suffix, target, caller, competitor) in COMPETITION {
        for reverse in [false, true] {
            let fx = Fixture::new();
            let left = fx.write(&format!("Left.{suffix}"), target);
            let use_name = if suffix == "hpp" {
                "Caller.cpp".to_string()
            } else {
                format!("Caller.{suffix}")
            };
            let caller_path = fx.write(&use_name, caller);
            let mut selected_id: Option<String> = None;
            for added in [false, true] {
                let mut paths = vec![left.clone(), caller_path.clone()];
                if added {
                    paths.push(fx.write(&format!("Right.{suffix}"), competitor));
                }
                if reverse {
                    paths.reverse();
                }
                for _ in 0..2 {
                    let result = extract_at(&fx.root, &paths);
                    let nodes = nodes(&result);
                    let methods = nodes
                        .values()
                        .filter(|n| {
                            n["source_file"].as_str().is_some_and(|s| !s.is_empty())
                                && n["label"] == ".setEnabled()"
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(methods.len(), 1 + usize::from(added), "{name}");
                    let selected = methods
                        .iter()
                        .filter(|n| {
                            file_name(n["source_file"].as_str().unwrap())
                                == format!("Left.{suffix}")
                        })
                        .map(|n| n["id"].as_str().unwrap().to_string())
                        .collect::<Vec<_>>();
                    assert_eq!(selected.len(), 1, "{name}");
                    let chosen = selected_id
                        .get_or_insert_with(|| selected[0].clone())
                        .clone();
                    assert_eq!(selected, vec![chosen.clone()], "{name}");
                    let method_ids = methods
                        .iter()
                        .map(|n| n["id"].as_str().unwrap())
                        .collect::<BTreeSet<_>>();
                    let found = edges(&result)
                        .iter()
                        .filter(|e| e["relation"] == "calls")
                        .filter(|e| {
                            let source = nodes.get(e["source"].as_str().unwrap());
                            label(source).trim_start_matches('.') == "run()"
                                && file_name(
                                    source.and_then(|n| n["source_file"].as_str()).unwrap_or(""),
                                ) == use_name
                                && method_ids.contains(e["target"].as_str().unwrap())
                        })
                        .map(|e| e["target"].as_str().unwrap().to_string())
                        .collect::<BTreeSet<_>>();
                    assert_eq!(
                        found,
                        BTreeSet::from([chosen]),
                        "{name} added={added} reverse={reverse}"
                    );
                }
            }
        }
    }
}

fn run_calls_set_enabled(result: &Value) -> Vec<Value> {
    targets(result, ".run()")
}

#[test]
fn absent_explicit_type_never_falls_back_to_bare_name() {
    for (suffix, target, caller) in [
        (
            "cs",
            "public class Builder { public void setEnabled(bool v) {} }\n",
            "class Caller { void run(Missing.Builder b) { b.setEnabled(true); } }\n",
        ),
        (
            "cs",
            "namespace Local { public class Left { public class Builder { public void setEnabled(bool v) {} } } }\n",
            "namespace Local { class Caller { void run(global::Left.Builder b) { b.setEnabled(true); } } }\n",
        ),
        (
            "kt",
            "package left\nobject Builder {\n fun setEnabled(v: Boolean) {}\n}\n",
            "import missing.Builder\nclass Caller {\n fun run() { Builder.setEnabled(true) }\n}\n",
        ),
    ] {
        let result = Fixture::new().extract(
            &[
                (format!("Left.{suffix}").as_str(), target),
                (format!("Caller.{suffix}").as_str(), caller),
            ],
            false,
        );
        assert!(run_calls_set_enabled(&result).is_empty(), "{caller}");
    }
}

#[test]
fn swift_nested_lexical_type_beats_unrelated_top_level_type() {
    let result = Fixture::new().extract(
        &[(
            "Types.swift",
            "class Outer {\n class Builder {\n static func setEnabled(_ v: Bool) {}\n }\n func run() { Builder.setEnabled(true) }\n}\nclass Builder {\n static func setEnabled(_ v: Bool) {}\n}\n",
        )],
        false,
    );
    let found = run_calls_set_enabled(&result);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["source_location"], "L3");
}

#[test]
fn swift_qualified_constructor_does_not_guess_an_unrelated_method() {
    for constructor in ["Right.Builder()", "Missing.Builder()"] {
        let source = format!(
            "class Left {{\n class Builder {{\n func setEnabled(_ v: Bool) {{}}\n }}\n}}\nclass Right {{\n class Builder {{}}\n}}\nclass Caller {{\n func run() {{\n let b = {constructor}\n b.setEnabled(true)\n }}\n}}\n"
        );
        let result = Fixture::new().extract(&[("Types.swift", source.as_str())], false);
        assert!(run_calls_set_enabled(&result).is_empty(), "{constructor}");
    }
}

#[test]
fn csharp_inherited_nested_lookup_does_not_bypass_a_missing_or_hidden_type() {
    for child in [
        "public class Child : Parent { public new class Builder {} }",
        "public class Child : Missing {}",
    ] {
        let source = format!(
            "public class Parent {{ public class Builder {{ public void setEnabled(bool v) {{}} }} }}\n{child}\npublic class Caller {{ public void run(Child.Builder b) {{ b.setEnabled(true); }} }}\n"
        );
        let result = Fixture::new().extract(&[("Types.cs", source.as_str())], false);
        assert!(run_calls_set_enabled(&result).is_empty(), "{child}");
    }
}

#[test]
fn csharp_qualified_type_respects_lexical_shadowing() {
    for (qualifier, namespace, type_path) in [
        ("Left.Builder", "Local", "Left.Builder"),
        ("global::Left.Builder", "Left", "Builder"),
    ] {
        let source = format!(
            "namespace Left {{ public class Builder {{ public void setEnabled(bool v) {{}} }} }}\nnamespace Local {{\n public class Left {{ public class Builder {{ public void setEnabled(bool v) {{}} }} }}\n public class Caller {{ public void run({qualifier} b) {{ b.setEnabled(true); }} }}\n}}\n"
        );
        let result = Fixture::new().extract(&[("Types.cs", source.as_str())], false);
        let nodes = nodes(&result);
        let owners = edges(&result)
            .iter()
            .filter(|e| e["relation"] == "method")
            .map(|e| {
                (
                    e["target"].as_str().unwrap().to_string(),
                    nodes[e["source"].as_str().unwrap()].clone(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let found = edges(&result)
            .iter()
            .filter(|e| {
                e["relation"] == "calls"
                    && label(nodes.get(e["source"].as_str().unwrap())) == ".run()"
            })
            .map(|e| owners[e["target"].as_str().unwrap()]["metadata"].clone())
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{qualifier}: {found:?}");
        assert_eq!(found[0]["namespace"], namespace, "{qualifier}");
        assert_eq!(found[0]["type_path"], type_path, "{qualifier}");
    }
}

#[test]
fn kotlin_import_alias_only_binds_its_local_name() {
    for (import, receiver, expected) in [
        ("import external.Builder as OtherBuilder", "Builder", true),
        ("import local.Builder as LocalBuilder", "LocalBuilder", true),
        (
            "import external.Builder as ExternalBuilder",
            "ExternalBuilder",
            false,
        ),
    ] {
        let caller = format!(
            "package local\n{import}\nclass Caller {{ fun run() {{ {receiver}.setEnabled(true) }} }}\n"
        );
        let result = Fixture::new().extract(
            &[
                (
                    "Left.kt",
                    "package local\nobject Builder { fun setEnabled(v: Boolean) {} }\n",
                ),
                ("Caller.kt", caller.as_str()),
            ],
            false,
        );
        let nodes = nodes(&result);
        let found = edges(&result)
            .iter()
            .filter(|e| {
                e["relation"] == "calls"
                    && label(nodes.get(e["source"].as_str().unwrap())) == ".run()"
            })
            .map(|e| {
                nodes[e["target"].as_str().unwrap()]["source_file"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .collect::<Vec<_>>();
        let want: Vec<String> = if expected {
            vec!["Left.kt".into()]
        } else {
            vec![]
        };
        assert_eq!(found, want, "{import}");
    }
}

const INCREMENTAL: [&str; 10] = [
    "csharp-nested",
    "csharp-namespace",
    "kotlin-imported-object",
    "swift-static",
    "swift-qualified-static",
    "swift-qualified-parameter",
    "swift-qualified-constructor",
    "swift-deep-qualified-constructor",
    "csharp-inherited-nested",
    "csharp-global-inherited-nested",
];

/// The calls from a `run()` to a `setEnabled()` in the `Left` file of a
/// built graph.
fn left_targets(root: &Path, left: &str) -> BTreeSet<String> {
    let graph = graph(root);
    let nodes = nodes(&graph);
    let last = |n: Option<&Value>| label(n).rsplit('.').next().unwrap_or("").to_string();
    edges(&graph)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter(|e| {
            let target = nodes.get(e["target"].as_str().unwrap());
            last(nodes.get(e["source"].as_str().unwrap())) == "run()"
                && last(target) == "setEnabled()"
                && file_name(target.and_then(|n| n["source_file"].as_str()).unwrap_or("")) == left
        })
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn changed_caller_keeps_unchanged_qualified_type_facts() {
    for backend in ["watch", "cli"] {
        for (name, suffix, target, caller, competitor) in COMPETITION {
            if !INCREMENTAL.contains(&name) {
                continue;
            }
            let fx = Fixture::new();
            fx.write(&format!("Left.{suffix}"), target);
            let use_path = fx.write(&format!("Caller.{suffix}"), caller);
            fx.write(&format!("Right.{suffix}"), competitor);
            let build = || {
                if backend == "watch" {
                    let result = watch::rebuild(
                        &fx.root,
                        &RebuildOptions {
                            incremental: true,
                            acquire_lock: false,
                            no_cluster: true,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    assert!(result.success, "{name}");
                } else {
                    let out = graphicle::cli::run(
                        &[
                            "extract",
                            fx.root.to_str().unwrap(),
                            "--code-only",
                            "--no-cluster",
                        ]
                        .iter()
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>(),
                    );
                    assert_eq!(out.exit_code, 0, "{name}: {}{}", out.stdout, out.stderr);
                }
            };
            let left = format!("Left.{suffix}");
            build();
            let before = left_targets(&fx.root, &left);
            assert_eq!(before.len(), 1, "{backend} {name}");
            fs::write(&use_path, format!("{caller}\n// changed caller\n")).unwrap();
            build();
            assert_eq!(left_targets(&fx.root, &left), before, "{backend} {name}");
        }
    }
}

// test_csharp_overloads.py

#[test]
fn overloads_in_struct_record_and_beside_other_members() {
    let result = Fixture::new().extract(
        &[(
            "L.cs",
            "public struct St { public void M(int a) { } public int M2 { get; } public void M(int a, int b) { } }\npublic record R { public void N() { } class Inner { public void N(int x) { } } public void N(int x) { } }\n",
        )],
        false,
    );
    let all = result["nodes"].as_array().unwrap();
    assert_eq!(
        all.iter()
            .filter(|n| n["id"].as_str().unwrap().starts_with("l_st_m") && n["label"] == ".M()")
            .count(),
        2
    );
    let n_ids = all
        .iter()
        .filter(|n| n["label"] == ".N()")
        .map(|n| n["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        n_ids,
        BTreeSet::from(["l_r_n", "l_r_n_46f8ab", "l_r_inner_n"])
    );
}

// test_csharp_extension_keyword_types.py

const KEYWORD_EXT: &str = "namespace Demo {\n    public static class BoolExt {\n        public static int ToVis(this System.Boolean v) { return 0; }\n    }\n    public static class CharExt {\n        public static bool IsWs(this char c) { return false; }\n    }\n    public static class IntExt {\n        public static int Twice(this Int32 i) { return i; }\n    }\n}\n";

fn keyword_host(body: &str) -> String {
    format!("namespace Demo {{\n    public class Host {{\n{body}    }}\n}}\n")
}

/// `_call_targets`: `Type.Method()` for every call leaving `caller`.
fn call_targets(result: &Value, caller: &str) -> BTreeSet<String> {
    let nodes = nodes(result);
    let owner = edges(result)
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label(nodes.get(e["source"].as_str().unwrap())).to_string(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter(|e| label(nodes.get(e["source"].as_str().unwrap())) == caller)
        .filter_map(|e| {
            let target = e["target"].as_str().unwrap();
            let l = label(nodes.get(target));
            l.starts_with('.').then(|| {
                format!(
                    "{}{l}",
                    owner.get(target).map(String::as_str).unwrap_or("?")
                )
            })
        })
        .collect()
}

#[test]
fn system_type_receiver_binds_keyword_extension() {
    for type_name in ["System.Char", "global::System.Char"] {
        let host = keyword_host(&format!(
            "        public void Use({type_name} c) {{ c.IsWs(); }}\n"
        ));
        let result = Fixture::new().extract(
            &[("Ext.cs", KEYWORD_EXT), ("Host.cs", host.as_str())],
            false,
        );
        assert_eq!(
            call_targets(&result, ".Use()"),
            BTreeSet::from(["CharExt.IsWs()".to_string()]),
            "{type_name}"
        );
    }
}

#[test]
fn system_alias_does_not_bind_a_keyword_extension() {
    let host = format!(
        "using System = Missing;\n{}",
        keyword_host("        public void Use(System.Char c) { c.IsWs(); }\n")
    );
    let result = Fixture::new().extract(
        &[("Ext.cs", KEYWORD_EXT), ("Host.cs", host.as_str())],
        false,
    );
    assert!(call_targets(&result, ".Use()").is_empty());
}

// test_ts_namespace.py

#[test]
fn namespace_members_still_extracted() {
    let result = Fixture::new().extract(
        &[(
            "n.ts",
            "namespace Shapes {\n  export class Circle {}\n  export function area() { return 0; }\n}\n",
        )],
        false,
    );
    let ids = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    for id in ["n_shapes", "n_shapes_circle", "n_area"] {
        assert!(ids.contains(id), "{id} not in {ids:?}");
    }
}
