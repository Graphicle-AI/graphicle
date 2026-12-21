// Adapted from Graphify 0.9.132 (d041a696, #6194), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_go_composite_literal_calls.py
//! A Go method call on a composite literal (`T{}.M()`, `(&T{}).M()`,
//! `pkg.T{}.M()`) resolves through the literal's type; a missing method or
//! an unimported package emits nothing.
mod compat132;
use compat132::*;

#[test]
fn go_composite_literal_calls_resolve_same_and_cross_package() {
    let c = Corpus::new();
    let result = c.run(&[
        ("go.mod", "module example.com/demo\ngo 1.21\n"),
        (
            "svc/svc.go",
            "package svc\ntype Svc struct{}\nfunc (Svc) Run() {}\nfunc (*Svc) PtrRun() {}\n",
        ),
        (
            "local.go",
            "package main\ntype Local struct{}\nfunc (Local) Ping() {}\nfunc (*Local) PtrPing() {}\n",
        ),
        (
            "main.go",
            "package main\nimport \"example.com/demo/svc\"\nfunc callCross() { svc.Svc{}.Run() }\nfunc callCrossPtr() { (&svc.Svc{}).PtrRun() }\nfunc callLocal() { Local{}.Ping() }\nfunc callLocalPtr() { (&Local{}).PtrPing() }\nfunc callMissingMethod() { svc.Svc{}.Missing() }\nfunc callUnimported() { unknown.Svc{}.Run() }\n",
        ),
    ]);
    let calls = pairs(&result, "calls");
    let has = |a: &str, b: &str| calls.contains(&(a.to_string(), b.to_string()));
    assert!(has("callCross()", ".Run()"), "{calls:?}");
    assert!(has("callCrossPtr()", ".PtrRun()"), "{calls:?}");
    assert!(has("callLocal()", ".Ping()"), "{calls:?}");
    assert!(has("callLocalPtr()", ".PtrPing()"), "{calls:?}");
    assert!(!has("callMissingMethod()", ".Run()"), "{calls:?}");
    assert!(!has("callUnimported()", ".Run()"), "{calls:?}");
}
