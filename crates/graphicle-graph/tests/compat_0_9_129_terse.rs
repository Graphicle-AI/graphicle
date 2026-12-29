// Adapted from Graphify 0.9.129 (#5952 5fb5a668, #5946 ce986e68, #5950
// 96a228ac, #5921 9a8a790c, #5948 f2735ced, #5943 cf0c76b5, #5905
// 551200a2), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_terse_commands.py
//! The terse lookups after Graphify 0.9.129: `importers` and `outline`
//! match a file target by source file, not by symbol labels, and accept a
//! dotted module name; `callers --depth` recurses only into each row's own
//! caller; `chain` finds a path back to a recursive start; `tests` fails
//! closed on an ambiguous name; null or empty `_src`/`_tgt` markers fall
//! back to the plain ends.
use graphicle::terse::{self, Answer, Hit, TerseGraph};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn graph(nodes: Value, links: Value) -> TerseGraph {
    TerseGraph::new(&json!({"nodes": nodes, "links": links}), Path::new("."))
}

fn out_words(a: &Answer) -> Vec<String> {
    a.out.split_whitespace().map(str::to_string).collect()
}

fn out_lines(a: &Answer) -> Vec<String> {
    a.out.lines().map(str::to_string).collect()
}

fn node(id: &str, label: &str, sf: &str) -> Value {
    json!({"id": id, "label": label, "source_file": sf, "source_location": "L1", "file_type": "code"})
}

// importers matches a file target by source_file, not by symbol labels

fn label_clash_graph() -> TerseGraph {
    let imp = |s: &str, t: &str, r: &str, sf: &str| json!({"source": s, "target": t, "relation": r, "source_file": sf, "source_location": "L1"});
    graph(
        json!([
            node("store", "store.py", "store.py"),
            node("store_Store", "Store", "store.py"),
            node("legacy", "legacy.py", "legacy.py"),
            // a class named like the module store.py, in another file
            node("legacy_store", "store", "legacy.py"),
            node("a", "a.py", "a.py"),
            node("b", "b.py", "b.py"),
            // an external module: no source_file, matched by label
            {"id": "json", "label": "json", "source_file": "", "file_type": "code"},
        ]),
        json!([
            imp("a", "store_Store", "imports", "a.py"),
            imp("a", "json", "imports", "a.py"),
            imp("b", "legacy_store", "imports", "b.py"),
        ]),
    )
}

#[test]
fn importers_ignores_a_symbol_named_like_the_file() {
    for (target, expected) in [
        ("store.py", vec!["a.py:1"]),
        ("store", vec!["a.py:1"]),
        ("legacy.py", vec!["b.py:1"]),
        ("json", vec!["a.py:1"]),
    ] {
        let r = terse::cmd_importers(&label_clash_graph(), target);
        assert_eq!(r.code, terse::EXIT_OK, "{target}: {}", r.err);
        assert_eq!(out_words(&r), expected, "{target}");
    }
}

#[test]
fn importers_bare_target_with_a_dotted_stem() {
    // `foo.test` is the stem of foo.test.ts, not a file name with an extension.
    let g = graph(
        json!([
            node("ft", "foo.test.ts", "foo.test.ts"),
            node("x", "x.ts", "x.ts")
        ]),
        json!([{"source": "x", "target": "ft", "relation": "imports_from", "source_file": "x.ts", "source_location": "L1"}]),
    );
    for target in ["foo.test", "foo.test.ts"] {
        let r = terse::cmd_importers(&g, target);
        assert_eq!(r.code, terse::EXIT_OK, "{target}");
        assert_eq!(out_words(&r), vec!["x.ts:1"], "{target}");
    }
}

#[test]
fn importers_exact_file_name_wins_over_a_longer_name_with_that_stem() {
    // `config.py` names config.py, not config.py.json (whose stem is config.py).
    let n = |id: &str, sf: &str| node(id, sf, sf);
    let imp = |s: &str, t: &str, sf: &str| json!({"source": s, "target": t, "relation": "imports_from", "source_file": sf, "source_location": "L1"});
    let g = graph(
        json!([
            n("c", "config.py"),
            n("cj", "config.py.json"),
            n("a", "a.py"),
            n("b", "b.ts")
        ]),
        json!([imp("a", "c", "a.py"), imp("b", "cj", "b.ts")]),
    );
    let r = terse::cmd_importers(&g, "config.py");
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(out_words(&r), vec!["a.py:1"]);
}

// importers with a dotted module name

fn module_graph() -> TerseGraph {
    let imp = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "imports_from", "source_file": sf, "source_location": loc});
    graph(
        json!([
            node("pkg_init", "__init__.py", "pkg/__init__.py"),
            node("pkg_store", "store.py", "pkg/store.py"),
            node("strings", "Strings.java", "src/com/acme/util/Strings.java"),
            node("app", "app.py", "app.py"),
            node("main", "Main.java", "src/com/acme/app/Main.java"),
        ]),
        json!([
            imp("app", "pkg_store", "app.py", "L1"),
            imp("app", "pkg_init", "app.py", "L2"),
            imp("main", "strings", "src/com/acme/app/Main.java", "L3"),
        ]),
    )
}

#[test]
fn importers_accepts_a_dotted_module_name() {
    for (target, expected) in [
        ("pkg.store", "app.py:1"),
        ("pkg", "app.py:2"), // the package's __init__.py
        ("com.acme.util.Strings", "src/com/acme/app/Main.java:3"),
        ("util.Strings", "src/com/acme/app/Main.java:3"),
    ] {
        let r = terse::cmd_importers(&module_graph(), target);
        assert_eq!(r.code, terse::EXIT_OK, "{target}: {}", r.err);
        assert_eq!(out_words(&r), vec![expected], "{target}");
    }
}

#[test]
fn importers_dotted_module_matches_whole_components_only() {
    for target in ["pkg.nope", "acme.Strings", "kg.store"] {
        let r = terse::cmd_importers(&module_graph(), target);
        assert_eq!(r.code, terse::EXIT_NOT_FOUND, "{target}: {}", r.out);
    }
}

// outline matches the target file by source_file, not by symbol labels

fn outline_graph() -> TerseGraph {
    let n = |id: &str, label: &str, sf: &str, line: u32, ft: &str| json!({"id": id, "label": label, "source_file": sf, "source_location": format!("L{line}"), "file_type": ft});
    graph(
        json!([
            n("config", "config.py", "config.py", 1, "code"),
            n("config_load", "load()", "config.py", 1, "code"),
            n("config_json", "config.json", "config.json", 1, "code"),
            n("config_json_debug", "debug", "config.json", 2, "code"),
            n("setup", "setup.md", "docs/setup.md", 1, "document"),
            // a Markdown heading named like the target file's stem
            n("setup_config", "config", "docs/setup.md", 1, "document"),
            n("setup_defaults", "Defaults", "docs/setup.md", 5, "document"),
        ]),
        json!([]),
    )
}

fn outline(target: &str) -> Vec<String> {
    out_lines(&terse::cmd_outline(&outline_graph(), target))
}

#[test]
fn outline_ignores_a_heading_named_like_the_file() {
    // `# config` in docs/setup.md is not the file config.py.
    assert_eq!(outline("config.py"), vec!["config.py:1  load()"]);
}

#[test]
fn outline_bare_stem_finds_the_file_not_a_same_named_symbol() {
    assert_eq!(
        outline("config"),
        vec!["config.json:2  debug", "config.py:1  load()"]
    );
}

#[test]
fn outline_of_the_doc_still_lists_its_headings() {
    assert_eq!(
        outline("setup.md"),
        vec!["docs/setup.md:1  config", "docs/setup.md:5  Defaults"]
    );
}

#[test]
fn outline_bare_target_with_a_dotted_stem() {
    let g = graph(
        json!([
            {"id": "ft", "label": "foo.test.ts", "source_file": "foo.test.ts", "source_location": "L1", "file_type": "code"},
            {"id": "ft_it", "label": "it_works()", "source_file": "foo.test.ts", "source_location": "L3", "file_type": "code"},
        ]),
        json!([]),
    );
    for target in ["foo.test", "foo.test.ts"] {
        let r = terse::cmd_outline(&g, target);
        assert_eq!(r.code, terse::EXIT_OK, "{target}");
        assert_eq!(out_lines(&r), vec!["foo.test.ts:3  it_works()"], "{target}");
    }
}

#[test]
fn outline_exact_file_name_wins_over_a_longer_name_with_that_stem() {
    let g = graph(
        json!([
            {"id": "c", "label": "load()", "source_file": "config.py", "source_location": "L1", "file_type": "code"},
            {"id": "cj", "label": "debug", "source_file": "config.py.json", "source_location": "L2", "file_type": "code"},
        ]),
        json!([]),
    );
    let r = terse::cmd_outline(&g, "config.py");
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(out_lines(&r), vec!["config.py:1  load()"]);
}

// callers --depth groups each row's children under its own caller

#[test]
fn callers_depth_groups_children_under_their_own_caller() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let src = top.join("src");
    fs::create_dir_all(&src).unwrap();
    let out = top.join("graphicle-out");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join(".graphicle_root"), src.to_str().unwrap()).unwrap();
    let f = |id: &str, sf: &str| json!({"id": id, "label": format!("{id}()"), "source_file": sf, "source_location": "L1", "file_type": "code", "_callable": true});
    let call = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc});
    let gp = out.join("graph.json");
    fs::write(
        &gp,
        json!({
            "directed": true, "multigraph": false,
            "nodes": [f("target", "t.py"), f("caller1", "a.py"), f("caller2", "b.py"), f("top1", "top1.py"), f("top2", "top2.py")],
            "links": [
                call("caller1", "target", "a.py", "L10"),
                call("caller1", "target", "a.py", "L12"),
                call("caller2", "target", "b.py", "L20"),
                call("top1", "caller1", "top1.py", "L5"),
                call("top2", "caller2", "top2.py", "L6"),
                // A cycle back to the target must not loop.
                call("target", "caller1", "t.py", "L2"),
            ],
        })
        .to_string(),
    )
    .unwrap();
    let empty = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { Some(vec![]) };
    let expected = vec![
        "a.py:10  caller1()",
        "  t.py:2  target()",
        "  top1.py:5  top1()",
        "a.py:12  caller1()",
        "b.py:20  caller2()",
        "  top2.py:6  top2()",
    ];
    for depth in ["2", "3"] {
        let argv: Vec<String> = ["target", "--depth", depth, "--graph", gp.to_str().unwrap()]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = terse::dispatch_with("callers", &argv, &empty);
        assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
        let tree: Vec<String> = out_lines(&r)
            .into_iter()
            .filter(|l| l != "source scan agrees")
            .collect();
        assert_eq!(tree, expected, "depth {depth}");
    }
}

// chain FROM TO where the path returns to FROM (recursion)

fn recursive_graph() -> TerseGraph {
    let f = |id: &str, line: u32| json!({"id": id, "label": format!("{id}()"), "source_file": "m.py", "source_location": format!("L{line}"), "file_type": "code", "_callable": true});
    let call = |s: &str, t: &str, line: u32| json!({"_src": s, "_tgt": t, "source": s, "target": t, "relation": "calls", "source_file": "m.py", "source_location": format!("L{line}")});
    graph(
        json!([f("fact", 1), f("f", 5), f("g", 9), f("h", 13)]),
        json!([
            call("fact", "fact", 2),
            call("f", "g", 6),
            call("g", "f", 10),
            call("h", "f", 14)
        ]),
    )
}

#[test]
fn chain_finds_a_path_back_to_a_recursive_start() {
    for (src, dst, expected) in [
        ("fact", "fact", vec!["m.py:2  fact() -> fact()"]),
        ("f", "f", vec!["m.py:6  f() -> g()", "m.py:10  g() -> f()"]),
        ("g", "g", vec!["m.py:10  g() -> f()", "m.py:6  f() -> g()"]),
        ("h", "g", vec!["m.py:14  h() -> f()", "m.py:6  f() -> g()"]),
    ] {
        let r = terse::cmd_chain(&recursive_graph(), src, dst);
        assert_eq!(r.code, terse::EXIT_OK, "{src} {dst}");
        assert_eq!(out_lines(&r), expected, "{src} {dst}");
    }
}

#[test]
fn chain_to_self_without_recursion_has_no_path() {
    let r = terse::cmd_chain(&recursive_graph(), "h", "h");
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.starts_with("no call path"), "{}", r.out);
}

// tests fails closed on an ambiguous name

#[test]
fn tests_ambiguous_fails_closed() {
    // alpha is defined twice (app.py:5 and other.py:3).
    let f = |id: &str, label: &str, sf: &str, loc: &str| json!({"id": id, "label": label, "source_file": sf, "source_location": loc, "file_type": "code", "_callable": true});
    let g = graph(
        json!([
            f("app_alpha", "alpha()", "app.py", "L5"),
            f("other_alpha", "alpha()", "other.py", "L3")
        ]),
        json!([]),
    );
    let r = terse::cmd_tests(&g, "alpha");
    assert_eq!(r.code, terse::EXIT_AMBIGUOUS);
    assert_eq!(r.out, "");
    assert!(r.err.contains("ambiguous"), "{}", r.err);
    assert!(
        r.err.contains("app.py:5") && r.err.contains("other.py:3"),
        "{}",
        r.err
    );
}

#[test]
fn tests_does_not_merge_same_named_definitions() {
    let f = |id: &str, label: &str, sf: &str, loc: &str| json!({"id": id, "label": label, "source_file": sf, "source_location": loc, "file_type": "code", "_callable": true});
    let call = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc});
    let g = graph(
        json!([
            f("csv_parse", "parse()", "csvfmt.py", "L1"),
            f("json_parse", "parse()", "jsonfmt.py", "L4"),
            f("t_csv", "test_csv()", "tests/test_csv.py", "L4"),
            f("t_json", "test_json()", "tests/test_json.py", "L4"),
        ]),
        json!([
            call("t_csv", "csv_parse", "tests/test_csv.py", "L5"),
            call("t_json", "json_parse", "tests/test_json.py", "L5"),
        ]),
    );
    let r = terse::cmd_tests(&g, "parse");
    assert_eq!(r.code, terse::EXIT_AMBIGUOUS);
    assert!(!r.out.contains("test_csv") && !r.out.contains("test_json"));
    let r = terse::cmd_tests(&g, "csvfmt.py:parse");
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(out_lines(&r), vec!["tests/test_csv.py:5  test_csv()"]);
}

// null or empty _src / _tgt markers

#[test]
fn terse_ignores_null_and_empty_src_tgt_markers() {
    let g = graph(
        json!([
            {"id": "caller", "label": "caller()", "source_file": "a.py", "source_location": "L1", "file_type": "code"},
            {"id": "callee", "label": "callee()", "source_file": "b.py", "source_location": "L2", "file_type": "code"},
        ]),
        json!([{"source": "caller", "target": "callee", "_src": null, "_tgt": "", "relation": "calls", "source_file": "a.py", "source_location": "L1"}]),
    );
    let none = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { None };
    let r = terse::cmd_callers_with(&g, "callee", 1, &none);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("a.py:1  caller()"), "{}", r.out);
    let r = terse::cmd_callees(&g, "caller");
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(
        r.out.contains("b.py:2") || r.out.contains("callee()"),
        "{}",
        r.out
    );
    assert_eq!(
        TerseGraph::edge_src(&json!({"_src": 0, "source": "fallback"})),
        "0"
    );
}

// Graphify 0.9.129 #5919 (4aa38631): extra path cases for the callers scan.
// Upstream runs rg; Graphicle scans in-process, so the real-rg cases check
// the in-process scan on the same trees. The fake-rg cases test parsing of
// rg's output, which Graphicle has no counterpart for.

const CALLER: &str = "def caller():\n    target()\n";

fn write(root: &Path, rel: &str, body: &str) {
    let f = root.join(rel);
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(f, body).unwrap();
}

fn hit(f: &str, ln: u64, text: &str) -> Hit {
    (f.to_string(), ln, text.to_string())
}

#[cfg(unix)]
#[test]
fn scan_hit_under_a_directory_with_a_colon() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("a:b");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("example.py"), CALLER).unwrap();
    assert_eq!(
        terse::scan_call_lines("target", &root, Some(&["*.py"])),
        Some(vec![hit("example.py", 2, "target()")])
    );
}

#[cfg(unix)]
#[test]
fn scan_hit_under_a_colon_subdirectory_of_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("plain");
    write(&root, "a:b/x.py", CALLER);
    assert_eq!(
        terse::scan_call_lines("target", &root, Some(&["*.py"])),
        Some(vec![hit("a:b/x.py", 2, "target()")])
    );
}

#[test]
fn scan_keeps_colon_digits_in_the_matched_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("plain");
    write(&root, "x.py", "def caller():\n    target(x[1:2:3])\n");
    assert_eq!(
        terse::scan_call_lines("target", &root, Some(&["*.py"])),
        Some(vec![hit("x.py", 2, "target(x[1:2:3])")])
    );
}

#[test]
fn scan_plain_project_path_is_relative_to_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("plain");
    write(&root, "pkg/x.py", CALLER);
    assert_eq!(
        terse::scan_call_lines("target", &root, Some(&["*.py"])),
        Some(vec![hit("pkg/x.py", 2, "target()")])
    );
}
