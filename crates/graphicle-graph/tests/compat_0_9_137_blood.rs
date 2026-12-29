// Adapted from Graphify 0.9.137 (844e7afe, 3bd47f0a, 1ecd1cd3), Apache-2.0;
// see NOTICE.md.
// Upstream: tests/test_blood_extractor.py, tests/test_blood_ast_extractor.py
//! The Blood language: both readers of a file, and the calls a dotted path
//! names over the whole corpus.
mod compat133;
use compat133::*;
use graphicle::detect::{FileType, classify_file};
use graphicle::extractors::blood::{extract_blood, extract_blood_text};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn write(corpus: &Corpus, text: &str) -> std::path::PathBuf {
    corpus.write("x.blood", text)
}

/// The file as the parse tree gives it.
fn tree(text: &str) -> Value {
    let corpus = Corpus::new();
    extract_blood(&write(&corpus, text))
}

/// The file as the text reader gives it. Upstream runs the tests that use it
/// on that reader only: the grammar takes neither a bare `impl` nor `provide`
/// before a body.
fn text(text: &str) -> Value {
    let corpus = Corpus::new();
    extract_blood_text(&write(&corpus, text))
}

/// The file as each reader gives it: the parse tree, then the text.
fn both(text: &str) -> [Value; 2] {
    let corpus = Corpus::new();
    let path = write(&corpus, text);
    [extract_blood(&path), extract_blood_text(&path)]
}

fn has(result: &Value, relation: &str, source: &str, target: &str) -> bool {
    pairs(result, relation).contains(&(source.to_string(), target.to_string()))
}

fn labels(result: &Value) -> BTreeSet<String> {
    all_labels(result).into_iter().collect()
}

fn has_labels(result: &Value, expected: &[&str]) {
    let labels = labels(result);
    for label in expected {
        assert!(labels.contains(*label), "{label}: {labels:?}");
    }
}

/// `(callee, is_member_call)` of the calls left to the passes over all files.
fn raw_calls(result: &Value) -> BTreeSet<(String, bool)> {
    result["raw_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["callee"].as_str().unwrap().to_string(),
                c["is_member_call"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn whole(files: &[(&str, &str)]) -> Value {
    run(files)
}

// ---- test_blood_extractor.py ----

#[test]
fn blood_files_are_code() {
    let corpus = Corpus::new();
    let path = write(&corpus, "fn main() -> () { }\n");
    assert_eq!(classify_file(&path), Some(FileType::Code));
    let result = corpus.extract(&[path]);
    has_labels(&result, &["main()"]);
}

#[test]
fn items_and_containment() {
    let corpus = Corpus::new();
    let path = corpus.write(
        "db.blood",
        "namespace app.db\n\nstruct User { id: i64, name: str }\ntype Month = u8 where self >= 1 && self <= 12\nconst MAX_ROWS: u64 = 1000\n\ntrait Store {\n    fn get(id: i64) -> User\n}\n\nfn build_user(id: i64) -> User {\n    User { id: id, name: \"x\" }\n}\n",
    );
    for result in [extract_blood(&path), extract_blood_text(&path)] {
        assert!(result.get("error").is_none());
        has_labels(
            &result,
            &[
                "app.db",
                "User",
                "Month",
                "MAX_ROWS",
                "Store",
                "build_user()",
                ".get()",
            ],
        );
        // The namespace holds the items, not the file.
        assert!(has(&result, "contains", "db.blood", "app.db"));
        assert!(has(&result, "contains", "app.db", "User"));
        assert!(has(&result, "contains", "app.db", "build_user()"));
        assert!(has(&result, "method", "Store", ".get()"));
    }
}

#[test]
fn enum_variants_are_cases() {
    for result in
        both("enum Shape {\n    Circle(f64),\n    Point,\n    Rect { w: f64, h: f64 },\n}\n")
    {
        let cases = pairs(&result, "case_of")
            .into_iter()
            .filter(|(source, _)| source == "Shape")
            .map(|(_, target)| target)
            .collect::<Vec<_>>();
        assert_eq!(cases, ["Circle", "Point", "Rect"]);
        let labels = labels(&result);
        assert!(!labels.contains("w") && !labels.contains("h"));
    }
}

#[test]
fn an_impl_gives_implements_and_methods() {
    for result in both(
        "struct User { id: i64 }\ntrait Store {\n    fn get(id: i64) -> User\n}\nimpl Store for User {\n    fn get(id: i64) -> User {\n        return build_user(id)\n    }\n}\nfn build_user(id: i64) -> User { User { id: id } }\n",
    ) {
        assert!(has(&result, "implements", "User", "Store"));
        assert!(has(&result, "method", "User", ".get()"));
        assert_eq!(labelled(&result, "User").len(), 1);
        assert!(has(&result, "calls", ".get()", "build_user()"));
    }
}

#[test]
fn an_impl_without_a_trait() {
    let result =
        text("struct Widget { w: i32 }\nimpl Widget {\n    fn render() -> () { self.draw() }\n}\n");
    assert!(pairs(&result, "implements").is_empty());
    assert!(has(&result, "method", "Widget", ".render()"));
    assert!(raw_calls(&result).contains(&("draw".into(), true)));
}

#[test]
fn effect_clauses_do_not_hide_the_body() {
    let result = text(
        "fn write_line(path: str) -> () needs { std.sys.Fs } fails { std.sys.IoError } provide { std.sys.MemFs } {\n    helper(path)\n}\nfn helper(p: str) -> () { }\n",
    );
    assert!(has(&result, "calls", "write_line()", "helper()"));
}

#[test]
fn a_function_with_an_expression_body() {
    for result in both("fn square(x: i32) -> i32 = x * x\nfn caller() -> i32 { square(3) }\n") {
        has_labels(&result, &["square()"]);
        assert!(has(&result, "calls", "caller()", "square()"));
    }
}

#[test]
fn member_and_path_calls_are_left_to_the_passes() {
    for result in both("fn run() -> () {\n    std.sys.Fs.open(\"x\")\n    thing.validate()\n}\n") {
        let calls = raw_calls(&result);
        assert!(calls.contains(&("open".into(), true)), "{calls:?}");
        assert!(calls.contains(&("validate".into(), true)), "{calls:?}");
        assert!(pairs(&result, "calls").is_empty());
    }
}

#[test]
fn comments_and_strings_do_not_break_the_reading() {
    for result in both(
        "// a comment with braces { ( ) } and the word fn struct\nfn f() -> () {\n    let s = \"a string with ) { and helper( inside\"\n    /// doc comment helper(\n    g()\n}\nfn g() -> () { }\n",
    ) {
        has_labels(&result, &["f()", "g()"]);
        assert!(has(&result, "calls", "f()", "g()"));
        assert!(!raw_calls(&result).iter().any(|(name, _)| name == "helper"));
    }
}

#[test]
fn without_a_namespace_the_file_holds_the_items() {
    for result in both("fn solo() -> () { }\n") {
        assert!(has(&result, "contains", "x.blood", "solo()"));
    }
}

#[test]
fn recur_is_no_call() {
    for result in
        both("fn count(n: u64) -> u64 {\n    loop (i = 0) {\n        recur(i + 1)\n    }\n}\n")
    {
        assert!(!raw_calls(&result).iter().any(|(name, _)| name == "recur"));
    }
}

#[test]
fn qualified_function_names() {
    for result in both(
        "namespace std;\npub fn std.Ordering.then(o: Ordering, other: Ordering) -> Ordering { o }\npub fn std.num.by_key(a: T, b: T) -> Ordering { cmp(a, b) }\n",
    ) {
        assert!(has(&result, "method", "Ordering", ".then()"));
        has_labels(&result, &["by_key()"]);
        assert!(!has(&result, "method", "Ordering", ".by_key()"));
    }
}

#[test]
fn qualified_type_declarations() {
    for result in both(
        "namespace std;\npub enum std.Option { None, Some(T) }\npub struct std.Vec { len: u64 }\npub service std.r#test.Asserts { fn check(ok: bool) -> () { } }\n",
    ) {
        // The last segment is the type; its prefix is no node of its own.
        has_labels(&result, &["Option", "Vec", "Asserts"]);
        assert_eq!(labelled(&result, "std").len(), 1);
        assert!(has(&result, "case_of", "Option", "None"));
        assert!(has(&result, "case_of", "Option", "Some"));
        assert!(has(&result, "method", "Asserts", ".check()"));
    }
}

#[test]
fn raw_identifiers() {
    for result in both(
        "namespace std;\npub fn std.r#test.fail_msg(label: str) -> str { frame(label) }\nfn frame(s: str) -> str { s }\n",
    ) {
        has_labels(&result, &["fail_msg()"]);
        assert!(!labels(&result).iter().any(|l| l.starts_with("test \"")));
        assert!(has(&result, "calls", "fail_msg()", "frame()"));
    }
}

#[test]
fn a_bare_fails_clause_is_not_the_body() {
    for result in both(
        "fn parse(s: str) -> i32 fails ParseError { helper(s) }\nfn helper(s: str) -> i32 { 0 }\n",
    ) {
        assert!(has(&result, "calls", "parse()", "helper()"));
    }
}

#[test]
fn package_manifest_dependencies() {
    for result in both(
        "/// docs\nPackage {\n    name: \"bawk2\"\n    entry: \"bawk2.main\"\n    deps: [Dep { name: \"regex\", caps: [] }, Dep { name: \"json\" }]\n    caps: [.Fs, .Env]\n}\n",
    ) {
        has_labels(&result, &["bawk2"]);
        let deps = pairs(&result, "imports")
            .into_iter()
            .filter(|(source, _)| source == "bawk2")
            .map(|(_, target)| target)
            .collect::<Vec<_>>();
        assert_eq!(deps, ["json", "regex"]);
    }
}

#[test]
fn workspace_manifest() {
    for result in both("Workspace {\n    members: [\"std\", \"apps/*\"]\n}\n") {
        assert!(has(&result, "contains", "x.blood", "Workspace"));
    }
}

#[test]
fn signature_types_are_references() {
    for result in both(
        "namespace app\nstruct Config { }\nstruct Report { }\nfn build(cfg: Config, n: u64) -> Report {\n    Report { }\n}\n",
    ) {
        assert_eq!(
            pairs(&result, "references"),
            [("build()", "Config"), ("build()", "Report")]
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .into()
        );
    }
}

#[test]
fn field_types_are_references() {
    for result in both(
        "namespace app\nstruct Inner { }\nstruct Outer {\n    inner: Inner,\n    count: u32,\n}\n",
    ) {
        assert_eq!(
            pairs(&result, "references"),
            [("Outer".to_string(), "Inner".to_string())].into()
        );
    }
}

#[test]
fn attributes_are_no_calls() {
    for result in both(
        "namespace app\n@derive(Debug, Clone)\n@inline(always)\nfn helper() -> () {\n    real()\n}\nfn real() -> () { }\n",
    ) {
        assert_eq!(raw_calls(&result), BTreeSet::new());
        assert_eq!(
            pairs(&result, "calls"),
            [("helper()".to_string(), "real()".to_string())].into()
        );
    }
}

#[test]
fn a_file_through_the_whole_extraction() {
    let result = whole(&[(
        "a.blood",
        "namespace pkg\nfn alpha() -> () { beta() }\nfn beta() -> () { }\n",
    )]);
    assert!(calls(&result, "alpha()", "beta()"));
}

// ---- test_blood_ast_extractor.py ----
// Upstream's three tests of a missing grammar have no counterpart: the
// grammar is linked into every build.

#[test]
fn a_function_of_a_service_is_a_method() {
    let result = tree(
        "namespace app;\nservice Clock { fn now(self) -> u64 fails { Err } { tick() } }\nfn tick() -> u64 { 0 }\n",
    );
    assert!(has(&result, "method", "Clock", ".now()"));
    assert!(!has(&result, "contains", "Clock", "now()"));
    assert!(has(&result, "calls", ".now()", "tick()"));
}

#[test]
fn a_call_inside_a_string_is_seen_in_the_tree() {
    let [tree, text] =
        both("namespace app;\nfn fmt() -> str { \"\" }\nfn label() -> str { \"${fmt()}\" }\n");
    assert!(has(&tree, "calls", "label()", "fmt()"));
    assert!(!has(&text, "calls", "label()", "fmt()"));
}

#[test]
fn a_body_taken_by_a_requires_clause_is_found() {
    let result = tree(
        "namespace app;\nfn helper() -> u64 { 0 }\nfn f(a: [u8]) -> u64 requires precheck(a) { helper() }\n",
    );
    assert!(has(&result, "calls", "f()", "helper()"));
}

#[test]
fn variants_and_payload_references() {
    let result =
        tree("namespace app;\nstruct Radius { r: u64 }\nenum Shape { Circle(Radius), Square }\n");
    assert!(has(&result, "case_of", "Shape", "Circle"));
    assert!(has(&result, "case_of", "Shape", "Square"));
    assert!(has(&result, "references", "Shape", "Radius"));
}

#[test]
fn a_manifest_is_read_from_its_text() {
    let [tree, text] = both("Package {\n  name: \"mylib\"\n  deps: [ { name: \"std\" } ]\n}\n");
    has_labels(&tree, &["mylib"]);
    assert_eq!(tree, text);
}

#[test]
fn a_free_function_call() {
    let result = tree("namespace app;\nfn a() -> u64 { b() }\nfn b() -> u64 { 0 }\n");
    assert!(has(&result, "calls", "a()", "b()"));
}

#[test]
fn calls_through_a_type_and_a_namespace_path() {
    let result = whole(&[(
        "x.blood",
        "namespace shop\nstruct Cart { total: u64 }\nfn Cart.new(n: u64) -> Cart { Cart { total: n } }\nfn by_key(x: u64) -> u64 { x }\nfn run(c: Cart) -> u64 {\n  let a = Cart.new(2)\n  let b = shop.by_key(5)\n  let t = c.total()\n  t\n}\n",
    )]);
    assert!(calls(&result, "run()", ".new()"));
    assert!(calls(&result, "run()", "by_key()"));
    // A method of a value is not guessed.
    assert!(!calls(&result, "run()", ".total()"));
    let edge = edges(&result)
        .iter()
        .find(|e| {
            e["relation"] == "calls" && label_of(&result, e["target"].as_str().unwrap()) == ".new()"
        })
        .unwrap();
    assert_eq!(edge["confidence"], "INFERRED");
    assert_eq!(edge["context"], "call");
}

#[test]
fn generic_calls_are_calls() {
    let result = whole(&[(
        "x.blood",
        "namespace app\nstruct Box { v: u64 }\nfn Box.make<T>(n: u64) -> Box { Box { v: n } }\nfn same<T>(x: u64) -> u64 { x }\nfn by_key<T>(x: u64) -> u64 { x }\nfn run() -> u64 {\n  let a = same<u64>(1)\n  let b = app.by_key<u64>(2)\n  let c = Box.make<u64>(3)\n  a\n}\n",
    )]);
    assert!(calls(&result, "run()", "same()"));
    assert!(calls(&result, "run()", "by_key()"));
    assert!(calls(&result, "run()", ".make()"));
}

#[test]
fn ambiguous_targets_stay_unbound() {
    let result = whole(&[(
        "x.blood",
        "namespace one\nfn pick() -> u64 { 0 }\nnamespace two\nfn pick() -> u64 { 1 }\nfn run(v: Thing) -> u64 { v.pick() }\n",
    )]);
    assert!(!calls(&result, "run()", "pick()"));
}

// ---- beyond upstream's tests ----

const TYPES: &str = "namespace shop\npub struct Cart { total: u64 }\npub fn Cart.new(n: u64) -> Cart { Cart { total: n } }\npub fn by_key(x: u64) -> u64 { x }\n";
const CALLER: &str =
    "namespace app\nfn run() -> u64 {\n  let a = Cart.new(2)\n  shop.by_key(5)\n}\n";

/// A call's path is kept in the cache of a file's extraction, and a run over
/// some changed files gives the graph of a full build: a caller that changes,
/// a target that changes, a second candidate that comes and goes.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let touched = format!("{CALLER}// touched\n");
    let without = "namespace shop\npub struct Cart { total: u64 }\n";
    let renamed = TYPES.replace("shop", "store").replace("Cart", "Bag");
    let moved = format!("// moved\n\n{TYPES}");
    let (_, edges) = matches_full_build(
        &[("types.blood", TYPES), ("app.blood", CALLER)],
        &[
            &[("app.blood", Some(&touched))],
            &[("types.blood", Some(without))],
            &[("types.blood", Some(&moved))],
            &[("other.blood", Some(TYPES))],
            &[("other.blood", None)],
            // The namespace a function is in, and the type a method is of.
            &[("types.blood", Some(&renamed))],
            &[("types.blood", None)],
            &[("types.blood", Some(TYPES))],
        ],
    );
    let targets = edges
        .iter()
        .filter(|e| e.2 == "calls" && e.3 == "INFERRED")
        .map(|e| e.1.as_str())
        .collect::<Vec<_>>();
    assert_eq!(targets, ["types_by_key", "types_cart_new"]);
}

/// Two files declare the type: the caller's own file decides, and a caller in
/// neither gets no edge.
#[test]
fn the_callers_file_settles_two_candidates() {
    let own = format!("{TYPES}fn run() -> Cart {{ Cart.new(1) }}\n");
    let result = whole(&[
        ("one.blood", &own),
        ("two.blood", TYPES),
        ("three.blood", CALLER),
    ]);
    let found = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                source_of(&result, e["source"].as_str().unwrap()),
                source_of(&result, e["target"].as_str().unwrap()),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(found, [("one.blood".to_string(), "one.blood".to_string())]);
}

/// The pass itself: an edge that is there already is not repeated, and a
/// record that is no pure path is left alone.
#[test]
fn the_pass_adds_each_call_once() {
    let node = |id: &str, label: &str| json!({"id": id, "label": label, "source_file": "a.blood"});
    let nodes = [
        node("t", "Cart"),
        node("m", ".new()"),
        node("f", "run()"),
        node("n", "shop"),
        node("g", "by_key()"),
    ];
    let call = |callee: &str, path: Value| {
        json!({"caller_nid": "f", "callee": callee, "is_member_call": true, "blood_path": path,
            "source_file": "a.blood", "source_location": "L3"})
    };
    let request = |edges: Value| {
        json!({"operation": "blood_dispatch.resolve", "nodes": nodes, "edges": edges,
        "per_file": [{"raw_calls": [
            call("new", json!(["Cart", "new"])), call("new", json!(["shop", "Cart", "new"])),
            call("by_key", json!(["shop", "by_key"])), call("by_key", json!(["by_key"])),
            call("by_key", Value::Null),
        ]}]})
    };
    let base = json!([
        {"source": "t", "target": "m", "relation": "method"},
        {"source": "n", "target": "g", "relation": "contains"},
        {"source": "f", "target": "g", "relation": "indirect_call"},
    ]);
    let result = graphicle::blood_dispatch::dispatch(&request(base)).unwrap();
    assert_eq!(
        result["edges"].as_array().unwrap()[3..],
        [
            json!({"source": "f", "target": "m", "relation": "calls", "confidence": "INFERRED",
            "context": "call", "source_file": "a.blood", "source_location": "L3", "weight": 1.0})
        ]
    );
}
