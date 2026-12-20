// Adapted from Graphify 0.9.130 (9fc3ded7, #6006), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_c_macro_block_calls.py
//! Calls inside a C/C++ block macro body (`FOR_EACH_ITEM(it) { ... }`,
//! which parses as a nested function definition) stay attributed to the
//! enclosing function; a local class's method keeps its own boundary.
use graphicle::api::{ExtractOptions, extract};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

fn calls(name: &str, code: &str) -> BTreeSet<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = root.join(name);
    fs::write(&source, code).unwrap();
    let r = extract(
        &[source],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let labels: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| {
            Some((
                labels.get(e["source"].as_str()?)?.to_string(),
                labels.get(e["target"].as_str()?)?.to_string(),
            ))
        })
        .collect()
}

fn has(c: &BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    c.contains(&(a.to_string(), b.to_string()))
}

const REPRO: &str = "
#define FOR_EACH_ITEM(it) for ((it) = head; (it) != 0; (it) = (it)->next)
struct item { struct item *next; };
static struct item *head;
void work(struct item *it) { (void)it; }
void log_done(void) {}
void process_all(void) {
    struct item *it;
    FOR_EACH_ITEM(it) {
        work(it);
    }
    log_done();
}
";

#[test]
fn call_inside_block_macro_is_kept() {
    for name in ["repro.c", "repro.cpp"] {
        let c = calls(name, REPRO);
        assert!(has(&c, "process_all()", "work()"), "{name}: {c:?}");
        assert!(has(&c, "process_all()", "log_done()"), "{name}: {c:?}");
    }
}

#[test]
fn atomic_block_style_macro() {
    for name in ["m.c", "m.cpp"] {
        let c = calls(
            name,
            "\nvoid work(void) {}\nvoid after(void) {}\nvoid a(void) { ATOMIC_BLOCK(ATOMIC_RESTORESTATE) { work(); } after(); }\n",
        );
        assert!(
            has(&c, "a()", "work()") && has(&c, "a()", "after()"),
            "{name}: {c:?}"
        );
    }
}

#[test]
fn cpp_foreach_with_declaration_argument() {
    let c = calls(
        "m.cpp",
        "\nvoid work() {}\nvoid after() {}\nvoid c() { BOOST_FOREACH(int x, v) { work(); } after(); }\n",
    );
    assert!(
        has(&c, "c()", "work()") && has(&c, "c()", "after()"),
        "{c:?}"
    );
}

#[test]
fn cpp_local_class_method_keeps_its_own_boundary() {
    let c = calls(
        "m.cpp",
        "\nvoid work() {}\nvoid after() {}\nvoid d() { struct L { void m() { work(); } }; after(); }\n",
    );
    assert!(has(&c, "d()", "after()"), "{c:?}");
    assert!(!has(&c, "d()", "work()"), "{c:?}");
}
