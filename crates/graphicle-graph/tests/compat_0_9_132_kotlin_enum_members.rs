// Adapted from Graphify 0.9.132 (7002bc49, #6188), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_enum_members.py
//! Kotlin method calls on enum constants resolve to the enum's method; an
//! unknown constant or an enum name shared by two packages emits nothing.
mod compat132;
use compat132::*;

fn has(calls: &std::collections::BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    calls.contains(&(a.to_string(), b.to_string()))
}

#[test]
fn kotlin_enum_constant_calls_resolve_across_files() {
    let c = Corpus::new();
    let result = c.run(&[
        (
            "Status.kt",
            "enum class Status {\n    OK, ERR;\n    fun log() {}\n}\n",
        ),
        (
            "Main.kt",
            "fun valid() { Status.OK.log() }\nfun missing() { Status.NOPE.log() }\n",
        ),
    ]);
    let calls = pairs(&result, "calls");
    assert!(has(&calls, "valid()", ".log()"), "{calls:?}");
    assert!(!has(&calls, "missing()", ".log()"), "{calls:?}");
}

#[test]
fn kotlin_package_qualified_enum_calls_and_ambiguity_guard() {
    let c = Corpus::new();
    let result = c.run(&[
        (
            "a/Status.kt",
            "package a\nenum class Status {\n    OK;\n    fun logA() {}\n    fun shared() {}\n}\n",
        ),
        (
            "b/Status.kt",
            "package b\nenum class Status {\n    OK;\n    fun shared() {}\n}\n",
        ),
        (
            "Main.kt",
            "fun qualified() { a.Status.OK.logA() }\nfun badConst() { a.Status.NOPE.logA() }\nfun ambiguous() { Status.OK.shared() }\n",
        ),
    ]);
    let calls = pairs(&result, "calls");
    assert!(has(&calls, "qualified()", ".logA()"), "{calls:?}");
    assert!(!has(&calls, "badConst()", ".logA()"), "{calls:?}");
    assert!(!has(&calls, "ambiguous()", ".shared()"), "{calls:?}");
}
