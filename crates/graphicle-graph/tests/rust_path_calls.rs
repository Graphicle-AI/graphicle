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

/// A graph of `files` as a build writes it, and the answer about a node.
struct Built {
    _dir: tempfile::TempDir,
    root: PathBuf,
}
impl Built {
    fn new(files: &[(&str, &str)]) -> Self {
        graphicle::rcfile::set_language_overrides(None);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let built = Self { _dir: dir, root };
        for (rel, text) in files {
            built.write(rel, text);
        }
        built.rebuild(false);
        built
    }
    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    fn rebuild(&self, incremental: bool) {
        let options = graphicle::watch::RebuildOptions {
            incremental,
            acquire_lock: false,
            no_cluster: true,
            ..Default::default()
        };
        let done = graphicle::watch::rebuild(&self.root, &options).unwrap();
        assert!(done.success);
    }
    fn neighbors(&self, file: &str, label: &str, filter: &str) -> String {
        let path = self.root.join(".graphicle/graph.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let graph: Value = serde_json::from_str(&text).unwrap();
        let nodes = graph["nodes"].as_array().unwrap();
        let id = nodes
            .iter()
            .find(|n| {
                let source = n["source_file"].as_str().unwrap().replace('\\', "/");
                n["label"] == label && source == file
            })
            .unwrap_or_else(|| panic!("no {label} in {file}"))["id"]
            .clone();
        let context = graphicle::serve::load_context(&path).unwrap();
        let args = serde_json::json!({"node_id": id, "relation_filter": filter});
        graphicle::serve::call_graph_tool(&context, "get_neighbors", &args, None).unwrap()
    }
    /// The line about calls that were not linked, if there is one.
    fn note(&self, file: &str, label: &str) -> Option<String> {
        let answer = self.neighbors(file, label, "");
        let mut notes = answer.lines().filter(|l| l.starts_with("Note: "));
        let note = notes.next().map(str::to_string);
        assert_eq!(notes.next(), None, "{answer}");
        note
    }
}

#[test]
fn an_answer_counts_the_path_calls_it_could_not_link() {
    let two = package("two") + "[dependencies]\none = { path = \"../one\" }\nserde = \"1\"\n";
    let built = Built::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n"),
        ("one/Cargo.toml", &package("one")),
        (
            "one/src/lib.rs",
            "mod store;\npub use store::forget;\npub struct Thing;\nimpl Thing { pub fn make() {} }\npub fn linked() {}\n",
        ),
        ("one/src/store.rs", "pub fn forget() {}\npub fn read() {}\n"),
        ("two/Cargo.toml", &two),
        (
            "two/src/lib.rs",
            "use one::Thing;\nuse std::fs;\nfn exported() { one::forget(); }\nfn again() { one::linked();\n    one::forget();\n}\nfn typed() { Thing::make(); }\nfn in_full() { one::Thing::make(); }\nfn elsewhere() { fs::read(); serde::read(); std::fs::read(); }\n",
        ),
    ]);
    assert_eq!(
        built.note("one/src/store.rs", "forget()").as_deref(),
        Some(
            "Note: 2 calls that name a `forget` by path could not be linked, so callers may be missing: two/src/lib.rs:L3 one::forget, two/src/lib.rs:L5 one::forget"
        )
    );
    assert_eq!(
        built.note("one/src/lib.rs", ".make()").as_deref(),
        Some(
            "Note: 2 calls that name a `make` by path could not be linked, so callers may be missing: two/src/lib.rs:L7 Thing::make, two/src/lib.rs:L8 one::Thing::make"
        )
    );
    // Everything that names it is linked; a path into the standard library
    // or a published crate names no function of this project.
    assert_eq!(built.note("one/src/lib.rs", "linked()"), None);
    assert_eq!(built.note("one/src/store.rs", "read()"), None);
    let calls = built.neighbors("one/src/store.rs", "forget()", "calls");
    assert!(calls.contains("\nNote: 2 calls"), "{calls}");
    let contains = built.neighbors("one/src/store.rs", "forget()", "contains");
    assert!(!contains.contains("Note: "), "{contains}");
}

#[test]
fn a_call_counted_is_of_that_name_and_type() {
    let built = Built::new(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "mod a;\nmod b;\npub use a::go;\npub fn filter() {}\n",
        ),
        (
            "src/a.rs",
            "pub fn go() {}\npub fn stay() {}\npub struct Left;\nimpl Left { pub fn new() {} pub fn go() {} }\npub struct Right;\nimpl Right { pub fn new() {} }\n",
        ),
        (
            "src/b.rs",
            "use crate::a::Left as Renamed;\nfn through() { crate::go(); }\nfn checked() { assert!(crate::go()); }\nfn linked() { crate::a::go(); assert!(stay()); }\nfn named() { assert!(Renamed::new()); }\nfn built_in() { crate::filter(); }\nfn generic<T: Default>() { T::go(); }\nfn variant() { crate::a::Kind::Go(1); }\n",
        ),
    ]);
    assert_eq!(
        built.note("src/a.rs", "go()").as_deref(),
        Some(
            "Note: 2 calls that name a `go` by path could not be linked, so callers may be missing: src/b.rs:L2 crate::go, src/b.rs:L3 crate::go"
        )
    );
    assert_eq!(built.note("src/a.rs", "stay()"), None);
    assert_eq!(built.note("src/a.rs", ".go()"), None);
    assert_eq!(
        built.note("src/lib.rs", "filter()").as_deref(),
        Some(
            "Note: 1 call that names a `filter` by path could not be linked, so callers may be missing: src/b.rs:L6 crate::filter"
        )
    );
    let text = std::fs::read_to_string(built.root.join(".graphicle/graph.json")).unwrap();
    let graph: Value = serde_json::from_str(&text).unwrap();
    let news = |owner: &str| {
        let edges = graph.get("links").or_else(|| graph.get("edges")).unwrap();
        let node = |id: &Value| {
            let nodes = graph["nodes"].as_array().unwrap();
            nodes.iter().find(|n| n["id"] == *id).unwrap().clone()
        };
        let edges = edges.as_array().unwrap().iter();
        edges
            .filter(|e| e["relation"] == "method" && node(&e["source"])["label"] == owner)
            .map(|e| node(&e["target"]))
            .find(|n| n["label"] == ".new()")
            .unwrap()["id"]
            .clone()
    };
    let context =
        graphicle::serve::load_context(&built.root.join(".graphicle/graph.json")).unwrap();
    for (owner, counted) in [("Left", true), ("Right", false)] {
        let args = serde_json::json!({"node_id": news(owner)});
        let answer =
            graphicle::serve::call_graph_tool(&context, "get_neighbors", &args, None).unwrap();
        assert_eq!(answer.contains("Note: 1 call that"), counted, "{answer}");
    }
}

#[test]
fn a_long_count_names_its_first_places() {
    let callers = (0..7)
        .map(|i| format!("fn c{i}() {{ crate::go(); }}\n"))
        .collect::<String>();
    let built = Built::new(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "mod a;\nmod b;\npub use a::go;\n"),
        ("src/a.rs", "pub fn go() {}\n"),
        ("src/b.rs", &callers),
    ]);
    let note = built.note("src/a.rs", "go()").unwrap();
    assert!(note.starts_with("Note: 7 calls that name"), "{note}");
    assert!(
        note.ends_with("src/b.rs:L5 crate::go, and 2 more"),
        "{note}"
    );
}

#[test]
fn an_update_keeps_the_count_of_calls_not_linked() {
    let caller = "fn go() { crate::forget(); }\n";
    let store = "pub fn forget() {}\n";
    let built = Built::new(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "mod store;\nmod user;\npub use store::forget;\n",
        ),
        ("src/store.rs", store),
        ("src/user.rs", caller),
    ]);
    let counted = built.note("src/store.rs", "forget()");
    assert!(counted.is_some());
    built.write("src/user.rs", &format!("{caller}// changed\n"));
    built.rebuild(true);
    assert_eq!(built.note("src/store.rs", "forget()"), counted);
    built.write("src/store.rs", &format!("{store}// changed\n"));
    built.rebuild(true);
    assert_eq!(built.note("src/store.rs", "forget()"), counted);
    built.write("src/user.rs", "fn go() { crate::store::forget(); }\n");
    built.rebuild(true);
    assert_eq!(built.note("src/store.rs", "forget()"), None);
}

#[test]
fn a_caller_the_answer_lists_is_not_counted_as_missing() {
    let built = Built::new(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "mod a;\nmod b;\n"),
        (
            "src/a.rs",
            "pub fn go(n: u8) { if n > 0 { assert!(crate::a::go(n - 1)); } }\n",
        ),
        (
            "src/b.rs",
            "fn listed() { crate::a::go(1); assert!(crate::a::go(2)); }\nfn missing() { assert!(crate::a::go(3)); }\n",
        ),
    ]);
    assert_eq!(
        built.note("src/a.rs", "go()").as_deref(),
        Some(
            "Note: 1 call that names a `go` by path could not be linked, so callers may be missing: src/b.rs:L2 crate::a::go"
        )
    );
}

#[test]
fn the_commands_that_list_callers_count_them_too() {
    let built = Built::new(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "mod a;\nmod b;\npub use a::go;\n"),
        ("src/a.rs", "pub fn go() {}\n"),
        ("src/b.rs", "fn through() {\n    crate::go();\n}\n"),
    ]);
    let note = "Note: 1 call that names a `go` by path could not be linked, so callers may be missing: src/b.rs:L2 crate::go\n";
    let path = built.root.join(".graphicle/graph.json");
    let run = |args: &[&str]| {
        let mut args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        args.extend(["--graph".to_string(), path.to_string_lossy().into_owned()]);
        graphicle::cli::run(&args).stdout
    };
    for args in [
        &["explain", "go()"][..],
        &["affected", "go()"],
        &["affected", "go()", "--relation", "calls"],
    ] {
        let answer = run(args);
        assert!(answer.contains(note), "{args:?}: {answer}");
    }
    let answer = run(&["affected", "go()", "--relation", "contains"]);
    assert!(!answer.contains("Note: "), "{answer}");
    // `callers` scans the source, which lists the line itself.
    let answer = run(&["callers", "go"]);
    assert!(
        answer.contains("src/b.rs:2") && !answer.contains("Note: "),
        "{answer}"
    );
    // Without the source it says how many there are.
    let text = std::fs::read_to_string(&path).unwrap();
    let graph: Value = serde_json::from_str(&text).unwrap();
    let graph = graphicle::terse::TerseGraph::new(&graph, &built.root);
    let answer = graphicle::terse::cmd_callers_with(&graph, "go", 1, &|_, _, _| None);
    assert!(answer.out.contains(note), "{}", answer.out);
}
