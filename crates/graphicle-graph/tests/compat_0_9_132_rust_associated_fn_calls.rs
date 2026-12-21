// Adapted from Graphify 0.9.132 (58dd8532, #6195), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_rust_associated_fn_calls.py
//! A Rust associated function called across files
//! (`crate::util::Boxed::make()`, a `use`-imported `Boxed::make()`) binds the
//! type's function; an ambiguous type or an unknown module binds nothing.
mod compat132;
use compat132::*;

fn has(calls: &std::collections::BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    calls.contains(&(a.to_string(), b.to_string()))
}

#[test]
fn rust_associated_fn_calls_resolve_qualified_and_imported() {
    let c = Corpus::new();
    let result = c.run(&[
        (
            "src/lib.rs",
            "pub mod util;\nuse crate::util::Boxed;\npub fn call_qual() { crate::util::Boxed::make(); }\npub fn call_bare() { Boxed::make(); }\npub fn call_std() { std::vec::Vec::new(); }\n",
        ),
        (
            "src/util.rs",
            "pub struct Boxed;\nimpl Boxed {\n    pub fn make() -> Self { Boxed }\n}\n",
        ),
    ]);
    let calls = pairs(&result, "calls");
    assert!(has(&calls, "call_qual()", ".make()"), "{calls:?}");
    assert!(has(&calls, "call_bare()", ".make()"), "{calls:?}");
}

#[test]
fn rust_associated_fn_calls_disambiguate_and_fail_closed() {
    let c = Corpus::new();
    let result = c.run(&[
        (
            "src/a.rs",
            "pub struct Item;\nimpl Item { pub fn build_a() -> Self { Item } pub fn shared() {} }\n",
        ),
        (
            "src/b.rs",
            "pub struct Item;\nimpl Item { pub fn shared() {} }\n",
        ),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub fn qual_a() { crate::a::Item::build_a(); }\npub fn ambig_bare() { Item::shared(); }\npub fn missing_mod() { crate::missing::Item::build_a(); }\n",
        ),
    ]);
    let calls = pairs(&result, "calls");
    assert!(has(&calls, "qual_a()", ".build_a()"), "{calls:?}");
    assert!(!has(&calls, "ambig_bare()", ".shared()"), "{calls:?}");
    assert!(!has(&calls, "missing_mod()", ".build_a()"), "{calls:?}");
}
