// Adapted from Graphify 0.9.127 (dcea6295) and 0.9.128 (33a7db70, 89ef1222),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_terse_commands.py
//! The terse `file:line` lookups `def`, `callers`, `callees`, `chain`,
//! `importers`, `tests` and `outline`, over a hand-built graph.json backed by
//! a real source tree. Upstream's `callers` cross-check runs `rg`; Graphicle
//! scans in-process ([`graphicle::terse::scan_call_lines`]), so the tests
//! that replaced `rg` with a stub pass a stub scanner instead, and the rg
//! output-parsing tests become checks of the scan on the same file names.
//! The scan and the source-line reads are confined to the project root;
//! the last tests check that.
use graphicle::terse::{self, Answer, Hit, TerseGraph};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

// Line numbers below match the nodes' source_location.
const APP_PY: &str = "# app module



def alpha():
    return beta()
    # prose about alpha


def beta():
    return gamma()



def gamma():
    return 42



class Widget:

    def run(self):
        return gamma()
";

const OTHER_PY: &str = "import app
from app import beta
def alpha():
    return 1
";

// helper.py calls beta() at L4; the graph has no edge for it, so the
// cross-check must report it as a graph miss.
const HELPER_PY: &str = "from app import beta
import app
def use():
    return beta()
";

const TEST_APP_PY: &str = "import app



def test_beta():
    app.gamma()
    app.beta()
";

fn node(id: &str, label: &str, sf: &str, loc: &str, ft: &str, callable: bool) -> Value {
    let mut n = json!({"id": id, "label": label, "source_file": sf, "source_location": loc, "file_type": ft});
    if callable {
        n["_callable"] = json!(true);
    }
    n
}

fn nodes() -> Vec<Value> {
    vec![
        node("app", "app.py", "app.py", "L1", "code", false),
        node("app_alpha", "alpha()", "app.py", "L5", "code", true),
        node("app_beta", "beta()", "app.py", "L10", "code", true),
        node("app_gamma", "gamma()", "app.py", "L15", "code", true),
        node("app_widget", "Widget", "app.py", "L20", "code", true),
        node("app_widget_run", ".run()", "app.py", "L22", "code", true),
        // Prose sharing app.py: never a symbol.
        node(
            "app_rationale",
            "Some prose about the alpha helper and its callers",
            "app.py",
            "L7",
            "rationale",
            false,
        ),
        node("other", "other.py", "other.py", "L1", "code", false),
        node("other_alpha", "alpha()", "other.py", "L3", "code", true),
        node("helper", "helper.py", "helper.py", "L1", "code", false),
        node(
            "tests_test_app",
            "test_app.py",
            "tests/test_app.py",
            "L1",
            "code",
            false,
        ),
        node(
            "tests_test_beta",
            "test_beta()",
            "tests/test_app.py",
            "L5",
            "code",
            true,
        ),
    ]
}

fn links() -> Vec<Value> {
    let call = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc});
    let rel = |s: &str, t: &str, r: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": r, "source_file": sf, "source_location": loc});
    vec![
        call("app_alpha", "app_beta", "app.py", "L6"),
        call("app_beta", "app_gamma", "app.py", "L11"),
        call("app_widget_run", "app_gamma", "app.py", "L23"),
        call("tests_test_beta", "app_gamma", "tests/test_app.py", "L6"),
        call("tests_test_beta", "app_beta", "tests/test_app.py", "L7"),
        rel("app_widget", "app_widget_run", "method", "app.py", "L22"),
        rel("app", "app_alpha", "contains", "app.py", "L5"),
        rel("app", "app_beta", "contains", "app.py", "L10"),
        rel("app", "app_gamma", "contains", "app.py", "L15"),
        rel("app", "app_widget", "contains", "app.py", "L20"),
        rel("other", "app", "imports", "other.py", "L1"),
        rel("helper", "app", "imports_from", "helper.py", "L1"),
    ]
}

struct Fixture {
    _dir: tempfile::TempDir,
    top: PathBuf,
    src: PathBuf,
    graph: String,
}

/// The source tree and its graph.json; the output folder's root marker
/// names the source tree.
fn write_graph(top: &Path, src: &Path, nodes: Vec<Value>, links: Vec<Value>) -> String {
    let out = top.join("graphicle-out");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join(".graphicle_root"), src.to_str().unwrap()).unwrap();
    let gp = out.join("graph.json");
    fs::write(
        &gp,
        json!({"directed": true, "multigraph": false, "nodes": nodes, "links": links}).to_string(),
    )
    .unwrap();
    gp.to_str().unwrap().to_string()
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let src = top.join("src");
    fs::create_dir_all(src.join("tests")).unwrap();
    fs::write(src.join("app.py"), APP_PY).unwrap();
    fs::write(src.join("other.py"), OTHER_PY).unwrap();
    fs::write(src.join("helper.py"), HELPER_PY).unwrap();
    fs::write(src.join("tests/test_app.py"), TEST_APP_PY).unwrap();
    let graph = write_graph(&top, &src, nodes(), links());
    Fixture {
        _dir: dir,
        top,
        src,
        graph,
    }
}

/// A terse command through the command line.
fn run(cmd: &str, args: &[&str], graph: &str) -> Answer {
    let mut argv = vec![cmd.to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    argv.extend(["--graph".to_string(), graph.to_string()]);
    let out = graphicle::cli::run(&argv);
    Answer {
        code: out.exit_code,
        out: out.stdout,
        err: out.stderr,
    }
}

/// A terse command with the `callers` scan replaced.
fn run_with(cmd: &str, args: &[&str], graph: &str, scan: terse::Scanner<'_>) -> Answer {
    let mut argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    argv.extend(["--graph".to_string(), graph.to_string()]);
    terse::dispatch_with(cmd, &argv, scan)
}

fn lines(text: &str) -> Vec<&str> {
    text.trim().lines().collect()
}

// def

#[test]
fn def_single() {
    let f = fixture();
    let r = run("def", &["gamma"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert_eq!(r.out.trim(), "app.py:15  def gamma():");
}

#[test]
fn def_lists_all_ambiguous() {
    let f = fixture();
    let r = run("def", &["alpha"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    let got = lines(&r.out);
    assert!(got.contains(&"app.py:5  def alpha():"), "{got:?}");
    assert!(got.contains(&"other.py:3  def alpha():"), "{got:?}");
    assert_eq!(got.len(), 2);
}

#[test]
fn def_file_qualifier() {
    let f = fixture();
    let r = run("def", &["other.py:alpha"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(r.out.trim(), "other.py:3  def alpha():");
}

#[test]
fn def_class_method() {
    // The Python method label is ".run()"; the class comes from the method edge.
    let f = fixture();
    let r = run("def", &["Widget.run"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(r.out.trim(), "app.py:22  def run(self):");
}

#[test]
fn def_not_found() {
    let f = fixture();
    let r = run("def", &["does_not_exist"], &f.graph);
    assert_eq!(r.code, terse::EXIT_NOT_FOUND);
    assert!(r.err.contains("not found"), "{}", r.err);
    assert!(r.err.contains("outline"), "{}", r.err);
}

#[test]
fn rationale_node_is_not_a_definition() {
    let f = fixture();
    let r = run("def", &["Some"], &f.graph);
    assert_eq!(r.code, terse::EXIT_NOT_FOUND);
}

// callers

#[test]
fn callers_lists_graph_sites() {
    let f = fixture();
    let r = run("callers", &["gamma"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert!(r.out.contains("app.py:11  beta()"), "{}", r.out);
    assert!(r.out.contains("app.py:23  .run()"), "{}", r.out);
    assert!(
        r.out.contains("tests/test_app.py:6  test_beta()"),
        "{}",
        r.out
    );
}

#[test]
fn callers_ambiguous_fails_closed() {
    let f = fixture();
    let r = run("callers", &["alpha"], &f.graph);
    assert_eq!(r.code, terse::EXIT_AMBIGUOUS);
    assert!(r.err.contains("ambiguous"), "{}", r.err);
    assert!(
        r.err.contains("app.py:5") && r.err.contains("other.py:3"),
        "{}",
        r.err
    );
}

#[test]
fn callers_scan_agrees() {
    // Hits that are all covered (a graph call site and the definition line).
    let f = fixture();
    let fake = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> {
        Some(vec![
            ("app.py".to_string(), 11, "return gamma()".to_string()),
            ("app.py".to_string(), 15, "def gamma():".to_string()),
        ])
    };
    let r = run_with("callers", &["gamma"], &f.graph, &fake);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("source scan agrees"), "{}", r.out);
    assert!(!r.out.contains("graph-miss"), "{}", r.out);
}

#[test]
fn callers_scan_flags_graph_miss() {
    // The real scan: helper.py calls beta() at L4 and the graph lacks it.
    let f = fixture();
    let r = run("callers", &["beta"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert!(r.out.contains("app.py:6  alpha()"), "{}", r.out);
    assert!(r.out.contains("graph-miss"), "{}", r.out);
    assert!(r.out.contains("helper.py:4"), "{}", r.out);
    let miss_block = r.out.split_once("graph-miss").unwrap().1;
    assert!(!miss_block.contains("app.py:10"), "{}", r.out);
    assert!(!miss_block.contains("app.py:6"), "{}", r.out);
}

#[test]
fn callers_scan_unavailable_degrades() {
    let f = fixture();
    let none = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { None };
    let r = run_with("callers", &["gamma"], &f.graph, &none);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("cross-check skipped"), "{}", r.out);
    assert!(r.out.contains("app.py:11  beta()"), "{}", r.out);
}

#[test]
fn callers_depth_indents() {
    let f = fixture();
    let empty = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { Some(vec![]) };
    let r = run_with("callers", &["gamma", "--depth", "2"], &f.graph, &empty);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    let got: Vec<&str> = r.out.lines().collect();
    assert!(
        got.iter().any(|l| l.starts_with("  app.py:6  alpha()")),
        "{got:?}"
    );
    assert!(
        got.iter().any(|l| l.starts_with("app.py:11  beta()")),
        "{got:?}"
    );
}

// callees

#[test]
fn callees() {
    let f = fixture();
    let r = run("callees", &["beta"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(r.out.trim(), "app.py:11  gamma()");
}

#[test]
fn callees_class_method() {
    let f = fixture();
    let r = run("callees", &["Widget.run"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("app.py:23  gamma()"), "{}", r.out);
}

// chain

#[test]
fn chain() {
    let f = fixture();
    let r = run("chain", &["alpha", "gamma"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    let got = lines(&r.out);
    assert_eq!(got[0], "app.py:6  alpha() -> beta()  return beta()");
    assert_eq!(got[1], "app.py:11  beta() -> gamma()  return gamma()");
}

#[test]
fn chain_no_path() {
    let f = fixture();
    let r = run("chain", &["gamma", "alpha"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("no call path"), "{}", r.out);
}

// importers

#[test]
fn importers() {
    let f = fixture();
    let r = run("importers", &["app.py"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("other.py:1"), "{}", r.out);
    assert!(r.out.contains("helper.py:1"), "{}", r.out);
}

#[test]
fn importers_module_name() {
    let f = fixture();
    let r = run("importers", &["app"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("other.py:1"), "{}", r.out);
}

// tests

#[test]
fn tests_command() {
    let f = fixture();
    let r = run("tests", &["beta"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(
        r.out.contains("tests/test_app.py:7  test_beta()"),
        "{}",
        r.out
    );
}

#[test]
fn tests_none() {
    let f = fixture();
    let r = run("tests", &["app.py:alpha"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert!(r.out.contains("no tests found"), "{}", r.out);
}

// outline

#[test]
fn outline() {
    let f = fixture();
    let r = run("outline", &["app.py"], &f.graph);
    assert_eq!(r.code, terse::EXIT_OK);
    assert_eq!(
        lines(&r.out),
        vec![
            "app.py:5  alpha()",
            "app.py:10  beta()",
            "app.py:15  gamma()",
            "app.py:20  Widget",
            "app.py:22  .run()",
        ]
    );
}

#[test]
fn outline_not_found() {
    let f = fixture();
    let r = run("outline", &["nope.py"], &f.graph);
    assert_eq!(r.code, terse::EXIT_NOT_FOUND);
}

// misc

#[test]
fn missing_graph_file() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent.json");
    let r = run("def", &["x"], absent.to_str().unwrap());
    assert_eq!(r.code, 1);
    assert!(r.err.contains("graph file not found"), "{}", r.err);
}

#[test]
fn usage_on_missing_arg() {
    let f = fixture();
    let r = run("chain", &["onlyone"], &f.graph);
    assert_eq!(r.code, 1);
    assert!(
        r.err
            .contains(&format!("Usage: {} chain", graphicle::cli::program())),
        "{}",
        r.err
    );
}

/// #5863 (33a7db70): upstream parses `rg --null` output so that Windows
/// paths and file names holding `:` or a newline come through whole. The
/// in-process scan has no output to parse; it reports such names as they
/// are, relative to the root with `/`.
#[cfg(unix)]
#[test]
fn scan_keeps_colon_and_newline_file_names_whole() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/helper.py"), "\n\n\n    return beta()\n").unwrap();
    fs::write(
        root.join("a:1:b.py"),
        "\n\n\n\n\n\n\n\n\n\n\n    x: int = beta()\n",
    )
    .unwrap();
    fs::write(root.join("weird\nname.py"), "\n\n\n    return beta()\r\n").unwrap();
    fs::write(root.join("ok.py"), "\n\n\n\n\n\n\n\n    beta()\n").unwrap();
    let globs = terse::ext_to_glob(".py");
    let mut hits = terse::scan_call_lines("beta", &root, globs).unwrap();
    hits.sort();
    assert_eq!(
        hits,
        vec![
            ("a:1:b.py".to_string(), 12, "x: int = beta()".to_string()),
            ("ok.py".to_string(), 9, "beta()".to_string()),
            ("pkg/helper.py".to_string(), 4, "return beta()".to_string()),
            ("weird\nname.py".to_string(), 4, "return beta()".to_string()),
        ]
    );
}

#[test]
fn callers_matches_backslash_source_files_against_scan_hits() {
    let dir = tempfile::tempdir().unwrap();
    let graph = TerseGraph::new(
        &json!({
            "nodes": [
                {"id": "a", "label": "alpha()", "source_file": "pkg\\app.py", "source_location": "L5"},
                {"id": "b", "label": "beta()", "source_file": "pkg\\app.py", "source_location": "L10"},
            ],
            "links": [
                {"source": "a", "target": "b", "relation": "calls", "source_file": "pkg\\app.py", "source_location": "L6"},
            ],
        }),
        dir.path(),
    );
    let fake = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> {
        Some(vec![
            ("pkg/app.py".to_string(), 6, "return beta()".to_string()),
            ("pkg/app.py".to_string(), 10, "def beta():".to_string()),
        ])
    };
    let r = terse::cmd_callers_with(&graph, "beta", 1, &fake);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert!(r.out.contains("source scan agrees"), "{}", r.out);
    assert!(!r.out.contains("graph-miss"), "{}", r.out);
}

/// Upstream fails closed on malformed `rg` output; the in-process scan
/// fails closed when the root cannot be read, and `callers` says so.
#[test]
fn scan_fails_closed_when_the_root_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent");
    assert!(terse::scan_call_lines("gamma", &absent, terse::ext_to_glob(".py")).is_none());
    let graph = TerseGraph::new(
        &json!({"nodes": [{"id": "g", "label": "gamma()", "source_file": "app.py", "source_location": "L1"}], "links": []}),
        &absent,
    );
    let r = terse::cmd_callers(&graph, "gamma", 1);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert!(r.out.contains("cross-check skipped"), "{}", r.out);
    assert!(!r.out.contains("scan agrees"), "{}", r.out);
}

/// #5848 (89ef1222): the cross-check covers the target's whole language
/// family, and nothing outside it.
#[test]
fn callers_scan_covers_the_whole_language_family() {
    let cases = [
        (
            "util.ts",
            "export function helper(n: number) { return n; }",
            "App.tsx",
            "export const boot = helper(3);",
        ),
        (
            "Button.jsx",
            "export function helper(s) { return s; }",
            "index.js",
            "export const title = helper('hi');",
        ),
        (
            "index.mjs",
            "export function helper(s) { return s; }",
            "cli.cjs",
            "module.exports = helper('x');",
        ),
        (
            "util.h",
            "static inline int helper(int n) { return n; }",
            "main.c",
            "int seed = helper(4);",
        ),
        (
            "Util.kt",
            "fun helper(n: Int): Int = n",
            "build.gradle.kts",
            "val seed = helper(4)",
        ),
    ];
    for (def_file, def_line, call_file, call_line) in cases {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let src = top.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(def_file), format!("{def_line}\n")).unwrap();
        fs::write(src.join(call_file), format!("{call_line}\n")).unwrap();
        // A same-named call in another language stays out of the check.
        fs::write(src.join("other.py"), "helper(1)\n").unwrap();
        let gp = write_graph(
            &top,
            &src,
            vec![
                json!({"id": "helper", "label": "helper()", "source_file": def_file, "source_location": "L1", "file_type": "code", "_callable": true}),
            ],
            vec![],
        );
        let r = run("callers", &["helper"], &gp);
        assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
        assert!(!r.out.contains("scan agrees"), "{def_file}: {}", r.out);
        let miss_block = r.out.split_once("graph-miss").unwrap().1;
        assert!(
            miss_block.contains(&format!("{call_file}:1")),
            "{def_file}: {}",
            r.out
        );
        assert!(!miss_block.contains("other.py"), "{def_file}: {}", r.out);
        assert!(
            !miss_block.contains(&format!("{def_file}:1")),
            "{def_file}: {}",
            r.out
        );
    }
}

#[test]
fn ext_to_glob_families_are_symmetric() {
    for ext in terse::known_extensions() {
        let globs = terse::ext_to_glob(ext).unwrap();
        assert!(globs.contains(&format!("*{ext}").as_str()), "{ext}");
        for g in globs {
            assert_eq!(terse::ext_to_glob(&g[1..]), Some(globs), "{ext} {g}");
        }
    }
}

// Graphicle: reads are confined as the `section` command's are.

#[test]
fn source_lines_outside_the_root_are_not_read() {
    let f = fixture();
    fs::write(f.top.join("outside.py"), "def secret():\n").unwrap();
    let outside = f.top.join("outside.py");
    let gp = write_graph(
        &f.top,
        &f.src,
        vec![
            node("up", "secret()", "../outside.py", "L1", "code", true),
            node(
                "abs",
                "secret2()",
                outside.to_str().unwrap(),
                "L1",
                "code",
                true,
            ),
            node(
                "unc",
                "secret3()",
                "//host/share/outside.py",
                "L1",
                "code",
                true,
            ),
        ],
        vec![],
    );
    let outside_loc = format!("{}:1", outside.to_str().unwrap());
    for (name, loc) in [
        ("secret", "../outside.py:1"),
        ("secret2", outside_loc.as_str()),
        ("secret3", "//host/share/outside.py:1"),
    ] {
        let r = run("def", &[name], &gp);
        assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
        assert_eq!(r.out.trim(), loc, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn links_out_of_the_root_are_neither_read_nor_scanned() {
    let f = fixture();
    let outside = f.top.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("leak.py"), "def beta():\n    beta()\n").unwrap();
    std::os::unix::fs::symlink(outside.join("leak.py"), f.src.join("leak.py")).unwrap();
    std::os::unix::fs::symlink(&outside, f.src.join("linked")).unwrap();
    let gp = write_graph(
        &f.top,
        &f.src,
        vec![node("leak", "leak_fn()", "leak.py", "L1", "code", true)],
        vec![],
    );
    let r = run("def", &["leak_fn"], &gp);
    assert_eq!(r.out.trim(), "leak.py:1", "{}", r.out);
    let hits = terse::scan_call_lines("beta", &f.src, terse::ext_to_glob(".py")).unwrap();
    assert!(
        hits.iter()
            .all(|(p, _, _)| !p.starts_with("leak") && !p.starts_with("linked")),
        "{hits:?}"
    );
    assert!(
        hits.iter().any(|(p, l, _)| p == "helper.py" && *l == 4),
        "{hits:?}"
    );
}

#[test]
fn scan_skips_hidden_ignored_noise_binary_and_large_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in [".hidden", "node_modules", "skipped", "kept"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let call = "beta()\n";
    fs::write(root.join(".hidden/a.py"), call).unwrap();
    fs::write(root.join("node_modules/a.py"), call).unwrap();
    fs::write(root.join("skipped/a.py"), call).unwrap();
    fs::write(root.join(".gitignore"), "skipped/\nignored.py\n").unwrap();
    fs::write(root.join("ignored.py"), call).unwrap();
    fs::write(root.join("binary.py"), b"beta()\n\0\0").unwrap();
    let mut large = String::from(call);
    while (large.len() as u64) <= terse::MAX_READ_BYTES {
        large.push_str("# filler line of text to pass the read cap\n");
    }
    fs::write(root.join("large.py"), large).unwrap();
    fs::write(root.join("kept/a.py"), call).unwrap();
    fs::write(root.join("a.txt"), call).unwrap();
    let hits = terse::scan_call_lines("beta", &root, terse::ext_to_glob(".py")).unwrap();
    assert_eq!(
        hits,
        vec![("kept/a.py".to_string(), 1, "beta()".to_string())]
    );
    // With no language family every text file is scanned.
    let mut all = terse::scan_call_lines("beta", &root, None).unwrap();
    all.sort();
    assert_eq!(
        all,
        vec![
            ("a.txt".to_string(), 1, "beta()".to_string()),
            ("kept/a.py".to_string(), 1, "beta()".to_string()),
        ]
    );
}

#[test]
fn printed_source_lines_are_redacted() {
    let f = fixture();
    fs::write(
        f.src.join("keys.py"),
        "def token():\n    return 'ghp_abcdefghijklmnopqrstuvwxyz0123456789'\n",
    )
    .unwrap();
    let gp = write_graph(
        &f.top,
        &f.src,
        vec![node("t", "token()", "keys.py", "L2", "code", true)],
        vec![],
    );
    let r = run("def", &["token"], &gp);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert!(r.out.starts_with("keys.py:2  return"), "{}", r.out);
    assert!(
        !r.out.contains("ghp_abcdefghijklmnopqrstuvwxyz"),
        "{}",
        r.out
    );
}

// Review follow-ups (9 Dec): upstream's caller tree at depth 2, the read
// cache across files, and the scan's limits.

/// Upstream's `walk` prints each row, then, when it may go one hop further,
/// walks every unvisited caller of the row's target (not only the row's own
/// caller): the callers of `beta` come under the first row printed, as in
/// Graphify 0.9.128's `cmd_callers` for the same graph.
#[test]
fn callers_depth_two_matches_upstreams_tree() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let src = top.join("src");
    fs::create_dir_all(&src).unwrap();
    let call = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc});
    let gp = write_graph(
        &top,
        &src,
        vec![
            node("alpha", "alpha()", "a.py", "L1", "code", true),
            node("beta", "beta()", "b.py", "L1", "code", true),
            node("gamma", "gamma()", "g.py", "L1", "code", true),
            node("entry", "entry()", "e.py", "L1", "code", true),
        ],
        vec![
            call("alpha", "gamma", "a.py", "L1"),
            call("beta", "gamma", "b.py", "L2"),
            call("entry", "beta", "e.py", "L3"),
        ],
    );
    let empty = |_: &str, _: &Path, _: Option<&[&str]>| -> Option<Vec<Hit>> { Some(vec![]) };
    let r = run_with("callers", &["gamma", "--depth", "2"], &gp, &empty);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert_eq!(
        r.out.lines().collect::<Vec<_>>(),
        vec![
            "a.py:1  alpha()",
            "  e.py:3  entry()",
            "b.py:2  beta()",
            "source scan agrees",
        ]
    );
}

/// The source lines of a path that goes from one file to another and back
/// are each read from the right file (one file's lines are kept at a time).
#[test]
fn chain_lines_alternate_between_files() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let src = top.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("x.py"), "def a():\n    b()\n\ndef c():\n    d()\n").unwrap();
    fs::write(src.join("y.py"), "def b():\n    c()\n").unwrap();
    let call = |s: &str, t: &str, sf: &str, loc: &str| json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc});
    let gp = write_graph(
        &top,
        &src,
        vec![
            node("a", "a()", "x.py", "L1", "code", true),
            node("b", "b()", "y.py", "L1", "code", true),
            node("c", "c()", "x.py", "L4", "code", true),
            node("d", "d()", "z.py", "L1", "code", true),
        ],
        vec![
            call("a", "b", "x.py", "L2"),
            call("b", "c", "y.py", "L2"),
            call("c", "d", "x.py", "L5"),
        ],
    );
    let r = run("chain", &["a", "d"], &gp);
    assert_eq!(r.code, terse::EXIT_OK, "{}", r.err);
    assert_eq!(
        lines(&r.out),
        vec![
            "x.py:2  a() -> b()  b()",
            "y.py:2  b() -> c()  c()",
            "x.py:5  c() -> d()  d()",
        ]
    );
}

/// A file-name pattern a library caller passes may be empty or start with a
/// character of more than one byte: the scan matches it, never panics.
#[test]
fn scan_takes_any_pattern_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("é.py"), "beta()\n").unwrap();
    let hits = terse::scan_call_lines("beta", &root, Some(&["é.py"][..])).unwrap();
    assert_eq!(hits, vec![("é.py".to_string(), 1, "beta()".to_string())]);
    let hits = terse::scan_call_lines("beta", &root, Some(&[""][..])).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
}

/// An ignore file larger than the read cap is not read whole: at the root
/// it fails the scan closed (the cross-check is reported as skipped).
#[test]
fn scan_fails_closed_on_an_oversized_ignore_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("a.py"), "beta()\n").unwrap();
    let mut big = String::new();
    while (big.len() as u64) <= terse::MAX_READ_BYTES {
        big.push_str("# a comment line in a large ignore file\n");
    }
    fs::write(root.join(".gitignore"), &big).unwrap();
    assert_eq!(
        terse::scan_call_lines("beta", &root, terse::ext_to_glob(".py")),
        None
    );
    // The same rules within the cap are read.
    fs::write(root.join(".gitignore"), "ignored.py\n").unwrap();
    assert_eq!(
        terse::scan_call_lines("beta", &root, terse::ext_to_glob(".py")),
        Some(vec![("a.py".to_string(), 1, "beta()".to_string())])
    );
}

/// On Windows `canonicalize` spells the root `\\?\C:\...`; the scan still
/// applies `.gitignore`, `.graphicleignore` and `.git/info/exclude`, whether
/// the caller names the root that way or in its plain spelling.
#[cfg(windows)]
#[test]
fn scan_applies_ignore_files_to_a_verbatim_or_plain_windows_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let verbatim = root.to_string_lossy().into_owned();
    let plain = verbatim
        .strip_prefix(r"\\?\")
        .expect("canonicalize gives a verbatim path")
        .to_string();
    for d in [".git/objects", ".git/refs", ".git/info", "kept"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(root.join(".git/info/exclude"), "excluded.py\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.py\n").unwrap();
    fs::write(root.join(".graphicleignore"), "project.py\n").unwrap();
    let call = "beta()\n";
    for f in ["excluded.py", "ignored.py", "project.py", "kept/a.py"] {
        fs::write(root.join(f), call).unwrap();
    }
    for spelled in [verbatim, plain.clone(), plain.replace('\\', "/")] {
        let hits = terse::scan_call_lines("beta", Path::new(&spelled), terse::ext_to_glob(".py"));
        assert_eq!(
            hits,
            Some(vec![("kept/a.py".to_string(), 1, "beta()".to_string())]),
            "{spelled}"
        );
    }
}
