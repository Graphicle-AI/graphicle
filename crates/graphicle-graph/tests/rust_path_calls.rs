//! Rust calls written as a path (#133): `super::f()`, `self::f()` and
//! `crate::f()` bind the function of the module they name, inline modules
//! included, and a path into another crate of the workspace binds there.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// `(caller, callee, file of the callee)` of every `calls` edge.
type Calls = BTreeSet<(String, String, String)>;

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths: Vec<PathBuf> = vec![];
    for (rel, text) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        if rel.ends_with(".rs") {
            paths.push(path);
        }
    }
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}
fn calls(files: &[(&str, &str)]) -> Calls {
    let result = run(files);
    let node = |id: &Value| {
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == *id)
            .unwrap()
    };
    let name = |id: &Value| {
        node(id)["label"]
            .as_str()
            .unwrap()
            .trim_matches(['.', '(', ')'])
            .to_string()
    };
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let file = node(&e["target"])["source_file"]
                .as_str()
                .unwrap()
                .replace('\\', "/");
            (name(&e["source"]), name(&e["target"]), file)
        })
        .collect()
}
fn expect(found: &Calls, wanted: &[(&str, &str, &str)]) {
    let wanted: Calls = wanted
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
    assert_eq!(*found, wanted);
}
fn package(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

#[test]
fn every_path_of_the_reported_workspace_binds() {
    let one = package("one");
    let two = package("two") + "[dependencies]\none = { path = \"../one\" }\n";
    let found = calls(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n"),
        ("one/Cargo.toml", &one),
        (
            "one/src/lib.rs",
            "pub mod store;\npub mod user;\npub fn probe() {}\npub fn bare() { probe(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn through_super() { super::probe(); }\n}\n",
        ),
        ("one/src/store.rs", "pub fn forget_all() {}\n"),
        (
            "one/src/user.rs",
            "use crate::store;\npub fn same_crate() { store::forget_all(); }\npub fn parent_module() { super::probe(); }\npub fn crate_root() { crate::probe(); }\n",
        ),
        ("two/Cargo.toml", &two),
        (
            "two/src/lib.rs",
            "use one::store;\npub fn other_crate() { store::forget_all(); }\npub fn other_crate_in_full() { one::store::forget_all(); }\n",
        ),
    ]);
    expect(
        &found,
        &[
            ("bare", "probe", "one/src/lib.rs"),
            ("through_super", "probe", "one/src/lib.rs"),
            ("parent_module", "probe", "one/src/lib.rs"),
            ("crate_root", "probe", "one/src/lib.rs"),
            ("same_crate", "forget_all", "one/src/store.rs"),
            ("other_crate", "forget_all", "one/src/store.rs"),
            ("other_crate_in_full", "forget_all", "one/src/store.rs"),
        ],
    );
}

#[test]
fn a_relative_path_names_one_module_among_namesakes() {
    let manifest = package("one");
    let found = calls(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "mod a;\nmod b;\npub fn go() {}\n"),
        (
            "src/a/mod.rs",
            "mod deep;\npub fn go() {}\npub fn up() { super::go(); }\npub fn here() { self::go(); }\n",
        ),
        (
            "src/a/deep.rs",
            "pub fn go() {}\npub fn parent() { super::go(); }\npub fn root() { super::super::go(); }\npub fn cousin() { super::super::b::go(); }\nmod inner {\n    fn nested() { super::go(); }\n    fn nested_parent() { super::super::go(); }\n}\n",
        ),
        (
            "src/b.rs",
            "pub fn go() {}\npub fn top() { crate::go(); }\npub fn into() { crate::a::deep::go(); }\n",
        ),
    ]);
    expect(
        &found,
        &[
            ("up", "go", "src/lib.rs"),
            ("here", "go", "src/a/mod.rs"),
            ("parent", "go", "src/a/mod.rs"),
            ("root", "go", "src/lib.rs"),
            ("cousin", "go", "src/b.rs"),
            ("nested", "go", "src/a/deep.rs"),
            ("nested_parent", "go", "src/a/mod.rs"),
            ("top", "go", "src/lib.rs"),
            ("into", "go", "src/a/deep.rs"),
        ],
    );
}

#[test]
fn a_function_of_an_inline_module_is_not_the_file_s_own() {
    let manifest = package("one");
    let found = calls(&[
        ("Cargo.toml", &manifest),
        (
            "src/lib.rs",
            "mod user;\npub use elsewhere::probe;\npub mod kit { pub fn tool() {} }\nmod tests {\n    fn probe() {}\n    fn wrong() { super::probe(); }\n}\n",
        ),
        (
            "src/user.rs",
            "pub fn wrong_too() { crate::probe(); }\npub fn right() { crate::kit::tool(); }\n",
        ),
    ]);
    expect(&found, &[("right", "tool", "src/lib.rs")]);
}

#[test]
fn another_crate_binds_by_its_name_and_only_when_it_is_known() {
    let one = package("one-kit");
    let named = package("odd") + "[lib]\nname = \"even\"\npath = \"code/root.rs\"\n";
    let two = package("two");
    let found = calls(&[
        ("one/Cargo.toml", &one),
        (
            "one/src/lib.rs",
            "pub mod store;\npub fn top() {}\npub mod nest { pub fn egg() {} }\n",
        ),
        (
            "one/src/main.rs",
            "fn top() {}\nfn main() { one_kit::top(); crate::top(); }\n",
        ),
        ("one/src/store.rs", "pub fn read() {}\npub fn forget() {}\n"),
        (
            "one/tests/it.rs",
            "fn top() {}\nfn checks() { one_kit::store::forget(); crate::top(); }\n",
        ),
        ("odd/Cargo.toml", &named),
        ("odd/code/root.rs", "pub fn start() {}\n"),
        ("two/Cargo.toml", &two),
        ("two/src/lib.rs", "mod a;\nmod b;\n"),
        (
            "two/src/a.rs",
            "use one_kit::{store as shelf, nest};\nuse even;\npub fn alias() { shelf::forget(); }\npub fn inline() { nest::egg(); }\npub fn root() { ::one_kit::top(); }\npub fn renamed() { even::start(); }\n",
        ),
        (
            "two/src/b.rs",
            "use std::store;\nuse tokio::nest;\npub fn std_one() { store::read(); }\npub fn outside() { nest::egg(); }\npub fn unknown() { serde::store::read(); }\n",
        ),
    ]);
    expect(
        &found,
        &[
            ("main", "top", "one/src/lib.rs"),
            ("main", "top", "one/src/main.rs"),
            ("checks", "forget", "one/src/store.rs"),
            ("checks", "top", "one/tests/it.rs"),
            ("alias", "forget", "one/src/store.rs"),
            ("inline", "egg", "one/src/lib.rs"),
            ("root", "top", "one/src/lib.rs"),
            ("renamed", "start", "odd/code/root.rs"),
        ],
    );
}

#[test]
fn a_module_of_the_caller_s_own_hides_a_crate_of_its_name() {
    let one = package("one");
    let two = package("two");
    let found = calls(&[
        ("one/Cargo.toml", &one),
        ("one/src/lib.rs", "pub fn go() {}\n"),
        ("two/Cargo.toml", &two),
        (
            "two/src/lib.rs",
            "mod one { pub use other::go; }\npub fn local() { one::go(); }\npub fn outer() { ::one::go(); }\n",
        ),
    ]);
    expect(&found, &[("outer", "go", "one/src/lib.rs")]);
}

#[test]
fn two_functions_the_path_could_name_bind_neither() {
    let manifest = package("one");
    let found = calls(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "mod user;\npub fn go() {}\n"),
        (
            "src/main.rs",
            "mod user;\nfn go() {}\nfn main() { crate::go(); }\n",
        ),
        (
            "src/user.rs",
            "pub fn unsure() { crate::go(); super::go(); }\n",
        ),
    ]);
    expect(&found, &[("main", "go", "src/main.rs")]);
}

#[test]
fn a_library_path_outside_the_package_is_not_followed() {
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().canonicalize().unwrap().join("lib.rs");
    std::fs::write(&file, "").unwrap();
    for (path, found) in [
        (file.to_string_lossy().into_owned(), false),
        ("../one/src/lib.rs".to_string(), false),
        ("./src/lib.rs".to_string(), true),
    ] {
        let manifest = format!("{}[lib]\npath = {path:?}\n", package("one"));
        let found_calls = calls(&[
            ("one/Cargo.toml", &manifest),
            ("one/src/lib.rs", "pub fn top() {}\n"),
            ("two/Cargo.toml", &package("two")),
            ("two/src/lib.rs", "fn go() { one::top(); }\n"),
        ]);
        assert_eq!(!found_calls.is_empty(), found, "{path}");
    }
}

/// The `calls` edges of the graph a rebuild wrote, by label.
fn stored_calls(root: &std::path::Path) -> BTreeSet<(String, String)> {
    let text = std::fs::read_to_string(root.join(".graphicle/graph.json")).unwrap();
    let graph: Value = serde_json::from_str(&text).unwrap();
    let label = |id: &Value| {
        let nodes = graph["nodes"].as_array().unwrap();
        let node = nodes.iter().find(|n| n["id"] == *id).unwrap();
        node["label"].as_str().unwrap().to_string()
    };
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect()
}

#[test]
fn an_update_of_one_file_keeps_what_a_full_build_binds() {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("one/Cargo.toml", &package("one"));
    let lib = "pub mod inner { pub fn nested() {} }\npub fn top() {}\n";
    write("one/src/lib.rs", lib);
    write("two/Cargo.toml", &package("two"));
    let caller = "fn go() { one::inner::nested(); one::top(); }\n";
    write("two/src/lib.rs", caller);
    let rebuild = |incremental: bool| {
        let options = graphicle::watch::RebuildOptions {
            incremental,
            acquire_lock: false,
            no_cluster: true,
            ..Default::default()
        };
        assert!(graphicle::watch::rebuild(&root, &options).unwrap().success);
        stored_calls(&root)
    };
    let wanted = BTreeSet::from([
        ("go()".to_string(), "nested()".to_string()),
        ("go()".to_string(), "top()".to_string()),
    ]);
    assert_eq!(rebuild(false), wanted);
    write("two/src/lib.rs", &format!("{caller}// changed\n"));
    assert_eq!(rebuild(true), wanted, "the caller's file changed");
    write("one/src/lib.rs", &format!("{lib}// changed\n"));
    assert_eq!(rebuild(true), wanted, "the called file changed");
}
