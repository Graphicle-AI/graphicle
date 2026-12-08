// Adapted from Graphify 0.9.109, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_underscore_ids.py
//! C++ member functions whose names differ only by a `_`, a `~` or by case
//! keep their own ids (Graphify 0.9.109, 8511aff1). The one public name
//! keeps its id, the others are salted; overloads stay one node.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(rel, text)| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        })
        .collect::<Vec<PathBuf>>();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        ..Default::default()
    };
    extract(&paths, &options).unwrap()
}

fn ids_by_label(result: &Value, source_file: &str) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in result["nodes"].as_array().unwrap() {
        if n["source_file"]
            .as_str()
            .unwrap_or("")
            .ends_with(source_file)
        {
            out.entry(n["label"].as_str().unwrap().to_string())
                .or_default()
                .push(n["id"].as_str().unwrap().to_string());
        }
    }
    out
}

fn one(ids: &BTreeMap<String, Vec<String>>, label: &str) -> String {
    let found = ids.get(label).cloned().unwrap_or_default();
    assert_eq!(found.len(), 1, "{label}: {found:?}");
    found[0].clone()
}

fn calls(result: &Value) -> BTreeSet<(String, String)> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has(calls: &BTreeSet<(String, String)>, source: &str, target: &str) -> bool {
    calls.contains(&(source.to_string(), target.to_string()))
}

const FOO: &str = "class Foo {
public:
    Foo() { helper(); }
    ~Foo() { other(); }
    void bar() { helper(); }
    void _bar() { other(); }
    void find(int x) { helper(); }
    void find(double x) { helper(); }
    void find_(int x) { other(); }
    void Run() {}
    void run() {}
    void helper() {}
    void other() {}
    void caller() { _bar(); bar(); find(1); find_(1); run(); Run(); }
};

void use(Foo& foo) { foo._bar(); foo.find_(2); }
";

#[test]
fn underscore_twin_keeps_its_own_node_and_calls() {
    let result = run(&[("src/foo.cpp", FOO)]);
    let ids = ids_by_label(&result, "foo.cpp");
    let (bar, ubar) = (one(&ids, ".bar()"), one(&ids, "._bar()"));
    let (helper, other, caller) = (
        one(&ids, ".helper()"),
        one(&ids, ".other()"),
        one(&ids, ".caller()"),
    );
    assert_ne!(bar, ubar);
    // The one public name keeps the plain id; members that collide with
    // nothing are untouched.
    assert!(bar.ends_with("_foo_bar") && helper.ends_with("_foo_helper"));
    let calls = calls(&result);
    assert!(has(&calls, &bar, &helper) && has(&calls, &ubar, &other));
    assert!(!has(&calls, &bar, &other) && !has(&calls, &ubar, &helper));
    assert!(has(&calls, &caller, &bar) && has(&calls, &caller, &ubar));
}

#[test]
fn trailing_underscore_twin_and_overloads() {
    let result = run(&[("src/foo.cpp", FOO)]);
    let ids = ids_by_label(&result, "foo.cpp");
    // Both `find` overloads stay one node; `find_` is its own.
    let (find, find_) = (one(&ids, ".find()"), one(&ids, ".find_()"));
    let (other, caller, user) = (
        one(&ids, ".other()"),
        one(&ids, ".caller()"),
        one(&ids, "use()"),
    );
    assert!(find != find_ && find.ends_with("_foo_find"));
    let calls = calls(&result);
    assert!(has(&calls, &find_, &other) && !has(&calls, &find, &other));
    assert!(has(&calls, &caller, &find) && has(&calls, &caller, &find_));
    assert!(has(&calls, &user, &find_) && has(&calls, &user, &one(&ids, "._bar()")));
}

#[test]
fn case_only_and_destructor_twins_are_kept() {
    let result = run(&[("src/foo.cpp", FOO)]);
    let ids = ids_by_label(&result, "foo.cpp");
    let (lower, upper, caller) = (
        one(&ids, ".run()"),
        one(&ids, ".Run()"),
        one(&ids, ".caller()"),
    );
    let (ctor, dtor) = (one(&ids, ".Foo()"), one(&ids, ".~Foo()"));
    assert!(lower != upper && ctor != dtor);
    let calls = calls(&result);
    assert!(has(&calls, &caller, &lower) && has(&calls, &caller, &upper));
    let other = one(&ids, ".other()");
    assert!(has(&calls, &dtor, &other) && !has(&calls, &ctor, &other));
}

const HEADER: &str = "class Foo {
public:
    void bar();
    void bar_();
    void helper();
    void other();
    void caller();
};
";

const SOURCE: &str = "#include \"foo.h\"
void Foo::bar() { helper(); }
void Foo::bar_() { other(); }
void Foo::caller() { bar(); bar_(); }
";

#[test]
fn split_header_calls_reach_each_twin() {
    let result = run(&[("src/foo.h", HEADER), ("src/foo.cpp", SOURCE)]);
    let ids = ids_by_label(&result, "foo.h");
    let (bar, bar_, caller) = (
        one(&ids, ".bar()"),
        one(&ids, ".bar_()"),
        one(&ids, ".caller()"),
    );
    assert_ne!(bar, bar_);
    let calls = calls(&result);
    assert!(has(&calls, &caller, &bar) && has(&calls, &caller, &bar_));
    let other = one(&ids, ".other()");
    assert!(has(&calls, &bar_, &other) && !has(&calls, &bar, &other));
}
