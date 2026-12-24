// Adapted from Graphify 0.9.133 (9af9a49b, #6243; 99c9286b and 392c5504,
// #6245), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_rust_struct_literal_receiver_calls.py,
// tests/test_rust_chained_factory_calls.py
//! Rust: a method called on a struct literal (`Foo {}.bar()`) or on a
//! factory call (`Foo::new().bar()`, `make_foo().bar()`) binds the one type
//! its receiver has, across files and on an incremental run.
mod compat133;
use compat133::*;

const LITERAL_UTIL: &str = "pub struct Boxed;\nimpl Boxed {\n    pub fn bar(&self) {}\n    pub fn ref_call(&self) {}\n    pub fn paren_call(&self) {}\n    pub fn self_lit() { Self {}.bar(); }\n}\n";
const LITERAL_LIB: &str = "pub mod util;\nuse crate::util::Boxed;\npub fn call_lit() { Boxed {}.bar(); }\npub fn call_ref() { (&Boxed {}).ref_call(); }\npub fn call_paren() { (Boxed {}).paren_call(); }\npub fn call_qual() { crate::util::Boxed {}.bar(); }\n";
const FACTORY_UTIL: &str = "pub struct Runner;\nimpl Runner {\n    pub fn execute(&self) {}\n}\npub struct Boxed;\nimpl Boxed {\n    pub fn new() -> Self { Boxed }\n    pub fn to_runner() -> Runner { Runner }\n    pub fn bar(&self) {}\n    pub fn ref_call(&self) {}\n    pub fn paren_call(&self) {}\n    pub fn self_chain() { Self::new().bar(); }\n}\npub fn make_boxed() -> Boxed { Boxed }\n";
const FACTORY_LIB: &str = "pub mod util;\nuse crate::util::{Boxed, make_boxed};\npub fn call_assoc() { Boxed::new().bar(); }\npub fn call_qual() { crate::util::Boxed::new().bar(); }\npub fn call_ref() { (&Boxed::new()).ref_call(); }\npub fn call_paren() { (Boxed::new()).paren_call(); }\npub fn call_free_factory() { make_boxed().bar(); }\npub fn call_cross_type() { Boxed::to_runner().execute(); }\n";

#[test]
fn struct_literal_receivers_resolve_cross_file() {
    let result = run(&[("src/lib.rs", LITERAL_LIB), ("src/util.rs", LITERAL_UTIL)]);
    for (caller, callee) in [
        ("call_lit()", ".bar()"),
        ("call_ref()", ".ref_call()"),
        ("call_paren()", ".paren_call()"),
        ("call_qual()", ".bar()"),
        (".self_lit()", ".bar()"),
    ] {
        assert!(calls(&result, caller, callee), "{caller} {callee}");
    }
}

#[test]
fn struct_literal_disambiguates_and_fails_closed() {
    let result = run(&[
        (
            "src/a.rs",
            "pub struct Item;\nimpl Item { pub fn only_a(&self) {} pub fn shared(&self) {} }\n",
        ),
        (
            "src/b.rs",
            "pub struct Item;\nimpl Item { pub fn shared(&self) {} }\npub struct Unimported;\nimpl Unimported { pub fn ping(&self) {} }\n",
        ),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub struct LocalA;\nimpl LocalA { pub fn dup(&self) {} }\npub struct LocalB;\nimpl LocalB { pub fn dup(&self) {} }\npub enum Marker { One }\npub fn qual_a() { crate::a::Item {}.only_a(); }\npub fn ambig_bare() { Item {}.shared(); }\npub fn unimported_bare() { Unimported {}.ping(); }\npub fn local_only() { LocalA {}.dup(); }\npub fn no_type_match() { LocalA {}.Marker(); }\n",
        ),
    ]);
    assert!(calls(&result, "qual_a()", ".only_a()"));
    assert!(!calls(&result, "ambig_bare()", ".shared()"));
    assert!(!calls(&result, "unimported_bare()", ".ping()"));
    assert!(!calls(&result, "no_type_match()", "Marker"));
    let dups = target_ids_from(&result, &id_of(&result, "local_only()"), "calls");
    assert_eq!(dups.len(), 1);
    assert!(dups.first().unwrap().contains("locala"), "{dups:?}");
}

#[test]
fn chained_factory_calls_resolve_cross_file() {
    let result = run(&[("src/lib.rs", FACTORY_LIB), ("src/util.rs", FACTORY_UTIL)]);
    for (caller, callee) in [
        ("call_assoc()", ".bar()"),
        ("call_qual()", ".bar()"),
        ("call_ref()", ".ref_call()"),
        ("call_paren()", ".paren_call()"),
        ("call_free_factory()", ".bar()"),
        ("call_cross_type()", ".execute()"),
        (".self_chain()", ".bar()"),
    ] {
        assert!(calls(&result, caller, callee), "{caller} {callee}");
    }
    let bar = target_ids_from(&result, &id_of(&result, "call_assoc()"), "calls");
    let edge = edges(&result)
        .iter()
        .find(|e| {
            e["relation"] == "calls"
                && label_of(&result, e["source"].as_str().unwrap()) == "call_assoc()"
                && label_of(&result, e["target"].as_str().unwrap()) == ".bar()"
        })
        .unwrap();
    assert_eq!(bar.len(), 2);
    assert_eq!(edge["confidence"], "INFERRED");
    assert_eq!(edge["confidence_score"], 0.85);
}

#[test]
fn chained_factory_resolves_a_blocklisted_builder_terminal() {
    let result = run(&[
        (
            "src/lib.rs",
            "pub mod util;\nuse crate::util::Builder;\npub fn make() { Builder::new().build(); }\npub fn go() { Builder::new().run(); }\n",
        ),
        (
            "src/util.rs",
            "pub struct Widget;\npub struct Builder;\nimpl Builder {\n    pub fn new() -> Self { Builder }\n    pub fn build(&self) -> Widget { Widget }\n    pub fn run(&self) {}\n}\n",
        ),
    ]);
    assert!(calls(&result, "make()", ".build()"));
    assert!(calls(&result, "go()", ".run()"));
}

#[test]
fn chained_factory_disambiguates_and_fails_closed() {
    let result = run(&[
        (
            "src/a.rs",
            "pub struct Item;\nimpl Item {\n    pub fn build_a() -> Self { Item }\n    pub fn only_a(&self) {}\n    pub fn shared(&self) {}\n}\npub fn make_result() -> Result<Item, ()> { Ok(Item) }\n",
        ),
        (
            "src/b.rs",
            "pub struct Item;\nimpl Item {\n    pub fn make_b() -> Self { Item }\n    pub fn shared(&self) {}\n}\n",
        ),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\nuse crate::a::make_result;\npub struct LocalA;\nimpl LocalA { pub fn make() -> Self { LocalA } pub fn dup(&self) {} }\npub struct LocalB;\nimpl LocalB { pub fn dup(&self) {} }\npub fn qual_a() { crate::a::Item::build_a().only_a(); }\npub fn ambig_bare() { Item::make_b().shared(); }\npub fn result_wrapped() { make_result().only_a(); }\npub fn local_only() { LocalA::make().dup(); }\n",
        ),
    ]);
    assert!(calls(&result, "qual_a()", ".only_a()"));
    assert!(!calls(&result, "ambig_bare()", ".shared()"));
    assert!(!calls(&result, "result_wrapped()", ".only_a()"));
    let dups: Vec<String> = target_ids_from(&result, &id_of(&result, "local_only()"), "calls")
        .into_iter()
        .filter(|id| label_of(&result, id) == ".dup()")
        .collect();
    assert_eq!(dups.len(), 1);
    assert!(dups[0].contains("locala"), "{dups:?}");
}

#[test]
fn an_edited_caller_resolves_against_unchanged_types() {
    for (lib, util, expected) in [
        (LITERAL_LIB, LITERAL_UTIL, 5),
        // Each factory call is a call too.
        (FACTORY_LIB, FACTORY_UTIL, 14),
    ] {
        for manifest in [None, Some("[package]\nname = \"demo\"\n")] {
            let edited = format!("{lib}// edited\n");
            let mut files = vec![("src/lib.rs", lib), ("src/util.rs", util)];
            files.extend(manifest.map(|m| ("Cargo.toml", m)));
            let (_, edges) = matches_full_build(&files, &[&[("src/lib.rs", Some(&edited))]]);
            assert_eq!(
                edges.iter().filter(|e| e.2 == "calls").count(),
                expected,
                "{edges:?}"
            );
        }
    }
}
