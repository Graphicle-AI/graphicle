// Adapted from Graphify 0.9.132 (12554d1e, #6058), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_go_factory_receiver_calls.py,
// tests/test_go_receiver_member_calls.py
//! A Go receiver bound by a factory call (`x := pkg.NewFoo()`, `x, err :=
//! NewFoo()`, `var x = NewFoo()`) or a chained `pkg.NewFoo().M()` resolves
//! through the factory's single return type; an external factory fabricates
//! nothing.
mod compat132;
use compat132::*;
use std::collections::BTreeSet;

fn calls(files: &[(&str, &str)]) -> BTreeSet<(String, String, String)> {
    let c = Corpus::new();
    let result = c.run(files);
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has(calls: &BTreeSet<(String, String, String)>, s: &str, t: &str, c: &str) -> bool {
    calls.contains(&(s.to_string(), t.to_string(), c.to_string()))
}

const GO_MOD: &str = "module example.com/app\ngo 1.21\n";
const BASE: &str = "package pkg\ntype Base struct{}\nfunc NewBase() *Base { return &Base{} }\nfunc (b *Base) Ping() {}\n";

#[test]
fn go_cross_package_factory_variable_resolves_method_call() {
    let calls = calls(&[
        ("go.mod", GO_MOD),
        ("pkg/base.go", BASE),
        (
            "main.go",
            "package main\nimport \"example.com/app/pkg\"\nfunc main() {\n  b := pkg.NewBase()\n  b.Ping()\n}\n",
        ),
    ]);
    assert!(
        has(&calls, "main_main", "pkg_base_newbase", "EXTRACTED"),
        "{calls:?}"
    );
    assert!(
        has(&calls, "main_main", "pkg_base_ping", "INFERRED"),
        "{calls:?}"
    );
}

#[test]
fn go_factory_tuple_with_error_resolves_method_call() {
    let calls = calls(&[
        ("go.mod", GO_MOD),
        (
            "pkg/base.go",
            "package pkg\ntype Base struct{}\nfunc NewBase() (*Base, error) { return &Base{}, nil }\nfunc (b *Base) Ping() {}\n",
        ),
        (
            "main.go",
            "package main\nimport \"example.com/app/pkg\"\nfunc main() {\n  b, err := pkg.NewBase()\n  _ = err\n  b.Ping()\n}\n",
        ),
    ]);
    assert!(
        has(&calls, "main_main", "pkg_base_ping", "INFERRED"),
        "{calls:?}"
    );
}

#[test]
fn go_chained_factory_call_resolves_method_call() {
    let calls = calls(&[
        ("go.mod", GO_MOD),
        ("pkg/base.go", BASE),
        (
            "main.go",
            "package main\nimport \"example.com/app/pkg\"\nfunc main() { pkg.NewBase().Ping() }\n",
        ),
    ]);
    assert!(
        has(&calls, "main_main", "pkg_base_newbase", "EXTRACTED"),
        "{calls:?}"
    );
    assert!(
        has(&calls, "main_main", "pkg_base_ping", "INFERRED"),
        "{calls:?}"
    );
}

#[test]
fn go_same_package_sibling_factory_resolves_method_call() {
    let calls = calls(&[
        ("go.mod", GO_MOD),
        ("pkg/base.go", BASE),
        (
            "pkg/use.go",
            "package pkg\nfunc Use() {\n  b := NewBase()\n  b.Ping()\n}\n",
        ),
    ]);
    assert!(
        has(&calls, "pkg_use_use", "pkg_base_ping", "INFERRED"),
        "{calls:?}"
    );
}

#[test]
fn go_external_factory_does_not_fabricate_method_call() {
    let calls = calls(&[
        ("go.mod", GO_MOD),
        (
            "other/other.go",
            "package other\ntype Base struct{}\nfunc (b *Base) Ping() {}\n",
        ),
        (
            "main.go",
            "package main\nimport \"example.com/ext\"\nfunc main() {\n  b := ext.NewBase()\n  b.Ping()\n}\n",
        ),
    ]);
    assert!(calls.is_empty(), "{calls:?}");
}

const GREETER: &str = "package svc\n\ntype Greeter struct{}\n\nfunc (g *Greeter) Greet() {}\n";

fn greet_edge(app: &str) -> bool {
    let c = Corpus::new();
    let greeter = format!("{GREETER}\nfunc NewGreeter() *Greeter {{ return &Greeter{{}} }}\n");
    let result = c.run(&[
        ("go.mod", "module example.com/app\ngo 1.21\n"),
        ("svc/greeter.go", &greeter),
        ("svc/app.go", app),
    ]);
    pairs(&result, "calls")
        .iter()
        .any(|(s, t)| s.contains("un()") && t == ".Greet()")
}

#[test]
fn a_var_declaration_from_a_factory_types_the_receiver() {
    assert!(greet_edge(
        "package svc\n\nfunc Run() {\n\tvar g = NewGreeter()\n\tg.Greet()\n}\n"
    ));
}

#[test]
fn a_constructor_return_types_the_receiver() {
    assert!(greet_edge(
        "package svc\n\nfunc Run() {\n\tg := NewGreeter()\n\tg.Greet()\n}\n"
    ));
}
