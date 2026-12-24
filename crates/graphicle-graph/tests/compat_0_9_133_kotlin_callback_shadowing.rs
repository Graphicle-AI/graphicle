// Adapted from Graphify 0.9.133 (0af6ba19, #6237), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_callback_shadowing.py
//! Kotlin: a function parameter named like a method of the class hides it
//! where the call could mean the callback; a class of another file can rule
//! the callback out, on an incremental run too.
mod compat133;
use compat133::*;
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;

/// `(caller, callee, line)` of every call in one file.
fn sites(code: &str) -> BTreeSet<(String, String, String)> {
    call_sites(&run(&[("Dispatch.kt", code)]))
        .into_iter()
        .collect()
}

fn call_sites(result: &Value) -> Vec<(String, String, String)> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                label_of(result, e["source"].as_str().unwrap()),
                label_of(result, e["target"].as_str().unwrap()),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn site(caller: &str, callee: &str, line: &str) -> (String, String, String) {
    (caller.into(), callee.into(), line.into())
}

#[test]
fn callback_does_not_steal_the_member_call_site() {
    assert_eq!(
        sites(
            "class Dispatch {\n    fun render(n: Int) = n > 0\n    fun test(n: Int, render: (Int) -> Boolean): Boolean {\n        if (!render(n)) return false\n        return this.render(n)\n    }\n    fun direct(n: Int) = render(n)\n    fun callback(n: Int, render: (Int) -> Boolean) = render(n)\n}\n"
        ),
        BTreeSet::from([
            site(".test()", ".render()", "L5"),
            site(".direct()", ".render()", "L7")
        ])
    );
}

#[test]
fn callback_capture_in_a_lambda_and_nested_argument_calls() {
    assert_eq!(
        sites(
            "class Dispatch {\n    fun render(n: Int) = n + 1\n    fun value() = 1\n    fun apply(render: (Int) -> Int) = run { render(value()) }\n}\n"
        ),
        BTreeSet::from([site(".apply()", ".value()", "L4")])
    );
}

#[test]
fn callback_parameter_must_be_applicable() {
    let found = sites(
        "class Dispatch {\n    fun render(n: Int) = n + 1\n    fun arity(render: () -> Int) = render(1)\n    fun literal(render: (String) -> Int) = render(1)\n    fun named(render: (Int) -> Int) = render(n = 1)\n    fun variable(n: Int, render: (String) -> Int) = render(n)\n    fun value(render: Int) = render(1)\n}\n",
    );
    let callers: BTreeSet<String> = found
        .into_iter()
        .filter(|(_, target, _)| target == ".render()")
        .map(|(caller, _, _)| caller)
        .collect();
    let expected = [
        ".arity()",
        ".literal()",
        ".named()",
        ".variable()",
        ".value()",
    ];
    assert_eq!(callers, expected.iter().map(|s| s.to_string()).collect());
}

#[test]
fn zero_argument_callback_and_local_function_parameter() {
    assert_eq!(
        sites(
            "class Dispatch {\n    fun render() = 1\n    fun outer(render: () -> Int) = render()\n    fun run() {\n        fun local(render: () -> Int) = render()\n        this.render()\n    }\n}\n"
        ),
        BTreeSet::from([site(".run()", ".render()", "L6")])
    );
}

#[test]
fn callback_with_a_top_level_class_input_must_accept_the_argument() {
    assert_eq!(
        sites(
            "class Widget\ntypealias Title = String\nclass Dispatch {\n    fun render(text: String): Int = text.length\n    fun literal(render: (Widget) -> Int) = render(\"hello\")\n    fun variable(text: String, render: (Widget) -> Int) = render(text)\n    fun same(item: Widget, render: (Widget) -> Int) = render(item)\n    fun compatible(render: (CharSequence) -> Int) = render(\"hello\")\n    fun alias(render: (Title) -> Int) = render(\"hello\")\n    fun broad(render: (Any) -> Int) = render(\"hello\")\n}\n"
        ),
        BTreeSet::from([
            site(".literal()", ".render()", "L5"),
            site(".variable()", ".render()", "L6")
        ])
    );
}

#[test]
fn callback_checks_the_type_behind_a_same_file_alias() {
    assert_eq!(
        sites(
            "class Dispatch {\n    fun render(n: Int) = n\n    fun literal(render: (Title) -> Int) = render(1)\n    fun variable(n: Int, render: (text: Heading) -> Int) = render(n)\n    fun compatible(render: (Heading) -> Int) = render(\"ok\")\n    fun broad(render: (Amount) -> Int) = render(1)\n    fun both(n: Count, render: (Title) -> Int) = render(n)\n    fun value(n: Count, render: (String) -> Int) = render(n)\n    fun match(n: Count, render: (Int) -> Int) = render(n)\n    fun foreign(n: other.Count, render: (String) -> Int) = render(n)\n}\ntypealias Heading = Title\ntypealias Title = String\ntypealias Amount = Number\ntypealias Count = Int\n"
        ),
        BTreeSet::from([
            site(".literal()", ".render()", "L3"),
            site(".variable()", ".render()", "L4"),
            site(".both()", ".render()", "L7"),
            site(".value()", ".render()", "L8"),
        ])
    );
}

#[test]
fn callback_does_not_guess_at_qualified_or_cyclic_aliases() {
    assert_eq!(
        sites(
            "typealias Title = String\ntypealias First = Second\ntypealias Second = First\nclass Dispatch {\n    fun render(n: Int) = n\n    fun qualified(render: (other.Title) -> Int) = render(1)\n    fun cyclic(render: (First) -> Int) = render(1)\n}\n"
        ),
        BTreeSet::new()
    );
}

#[test]
fn lambda_argument_keeps_a_member_when_the_callback_requires_a_value() {
    assert_eq!(
        sites(
            "typealias Count = Int\nclass Widget\nclass Dispatch {\n    fun render(block: () -> Unit) {}\n    fun trailing(render: (Int) -> Int) { render { } }\n    fun inside(render: (Int) -> Int) { render({ }) }\n    fun alias(render: (Count) -> Int) { render { } }\n    fun custom(render: (Widget) -> Int) { render({ }) }\n    fun wrapped(render: (Int) -> Int) { render((work@{ })) }\n}\n"
        ),
        BTreeSet::from([
            site(".trailing()", ".render()", "L5"),
            site(".inside()", ".render()", "L6"),
            site(".alias()", ".render()", "L7"),
            site(".custom()", ".render()", "L8"),
            site(".wrapped()", ".render()", "L9"),
        ])
    );
}

#[test]
fn trailing_lambda_matches_the_last_input_and_keeps_nested_calls() {
    assert_eq!(
        sites(
            "class Dispatch {\n    fun render(n: Int, block: () -> Unit) {}\n    fun trace() {}\n    fun member(render: (Int, String) -> Unit) { render(1) { trace() } }\n    fun callback(render: (Int, () -> Unit) -> Unit) { render(1) { trace() } }\n}\n"
        ),
        BTreeSet::from([
            site(".member()", ".render()", "L4"),
            site(".member()", ".trace()", "L4"),
            site(".callback()", ".trace()", "L5"),
        ])
    );
}

#[test]
fn compatible_lambdas_do_not_call_the_member() {
    assert_eq!(
        sites(
            "fun interface Action {\n    fun run()\n}\nclass Dispatch {\n    fun render(block: () -> Unit) {}\n    fun trailing(render: (() -> Unit) -> Unit) { render { } }\n    fun inside(render: (() -> Unit) -> Unit) { render({ }) }\n    fun sam(render: (Action) -> Unit) { render { } }\n    fun broad(render: (Any) -> Unit) { render({ }) }\n    fun invoked(render: (Int) -> Unit) { render({ 1 }()) }\n}\n"
        ),
        BTreeSet::new()
    );
}

#[test]
fn external_callback_class_and_alias_use_the_same_cached_caller() {
    let corpus = Corpus::new();
    let caller = corpus.write(
        "Dispatch.kt",
        "package app\nimport model.Widget as Input\nclass Dispatch {\n    fun draw(text: String) {}\n    fun literal(draw: (Input) -> Unit) { draw(\"hello\") }\n    fun variable(s: String, draw: (model.Widget) -> Unit) { draw(s) }\n    fun same(w: Input, draw: (Input) -> Unit) { draw(w) }\n}\n",
    );
    let only = |paths: &[std::path::PathBuf]| call_sites(&corpus.extract(paths));
    assert_eq!(only(std::slice::from_ref(&caller)), vec![]);
    let types = corpus.write("Types.kt", "package model\nclass Widget\n");
    let expected = vec![
        site(".literal()", ".draw()", "L5"),
        site(".variable()", ".draw()", "L6"),
    ];
    assert_eq!(only(&[caller.clone(), types.clone()]), expected);
    let context = corpus.extract(std::slice::from_ref(&types));
    let result = extract(
        std::slice::from_ref(&caller),
        &ExtractOptions {
            resolution_context_nodes: nodes(&context).clone(),
            ..corpus.options()
        },
    )
    .unwrap();
    assert_eq!(call_sites(&result), expected);
    corpus.write("Types.kt", "package model\ntypealias Widget = String\n");
    assert_eq!(only(&[types, caller]), vec![]);
}

#[test]
fn external_callback_requires_an_unambiguous_class_in_scope() {
    let caller = "package app\nclass Dispatch {\n    fun render(block: () -> Unit) {}\n    fun member(render: (Widget) -> Unit) { render { } }\n    fun callback(render: (Action) -> Unit) { render { } }\n    fun missing(render: (other.Widget) -> Unit) { render { } }\n    fun <Widget> generic(render: (Widget) -> Unit) { render { } }\n}\n";
    let types = "package app\nclass Widget\nfun interface Action { fun run() }\n";
    let lines = |files: &[(&str, &str)]| -> Vec<String> {
        call_sites(&run(files))
            .into_iter()
            .map(|(_, _, line)| line)
            .collect()
    };
    assert_eq!(
        lines(&[("Dispatch.kt", caller), ("Types.kt", types)]),
        ["L4"]
    );
    assert!(
        lines(&[
            ("Dispatch.kt", caller),
            ("Types.kt", types),
            ("Duplicate.kt", "package app\nclass Widget\n"),
        ])
        .is_empty()
    );
}

#[test]
fn incremental_callback_rechecks_changes_to_the_input_declaration() {
    let caller = "import model.Widget as Input\nclass Dispatch {\n    fun draw(text: String) {}\n    fun run(draw: (Input) -> Unit) { draw(\"hello\") }\n}\n";
    let edited = caller.replace("hello", "bye");
    let class = "package model\nclass Widget\n";
    let alias = "package model\ntypealias Widget = String\n";
    let before = [("Dispatch.kt", caller), ("Types.kt", class)];
    let has_call = |steps: &[&[(&str, Option<&str>)]]| {
        matches_full_build(&before, steps)
            .1
            .iter()
            .any(|e| e.2 == "calls")
    };
    let edit: &[(&str, Option<&str>)] = &[("Dispatch.kt", Some(&edited))];
    let to_alias: &[(&str, Option<&str>)] = &[("Types.kt", Some(alias))];
    let to_class: &[(&str, Option<&str>)] = &[("Types.kt", Some(class))];
    let gone: &[(&str, Option<&str>)] = &[("Types.kt", None)];
    assert!(has_call(&[edit]));
    assert!(!has_call(&[edit, to_alias]));
    assert!(has_call(&[edit, to_alias, to_class]));
    assert!(!has_call(&[gone]));
    assert!(has_call(&[gone, to_class]));
}

#[test]
fn external_callback_preserves_the_first_actual_member_call() {
    let caller = "class Dispatch {\n    fun draw(text: String) {}\n    fun run(draw: (Widget) -> Unit) {\n        draw(\"first\")\n        this.draw(\"second\")\n    }\n}\n";
    for (declaration, line) in [
        ("class Widget\n", "L4"),
        ("typealias Widget = String\n", "L5"),
    ] {
        assert_eq!(
            call_sites(&run(&[("Dispatch.kt", caller), ("Types.kt", declaration)])),
            vec![site(".run()", ".draw()", line)],
            "{declaration}"
        );
    }
}

#[test]
fn callback_tracks_every_input_even_if_the_first_rules_it_out() {
    let result = run(&[
        ("Types.kt", "class First\nclass Second\n"),
        (
            "Dispatch.kt",
            "class Dispatch {\n    fun draw(a: String, b: String) {}\n    fun run(draw: (First, Second) -> Unit) { draw(\"a\", \"b\") }\n}\n",
        ),
    ]);
    assert_eq!(
        node(&result, ".run()")["_kotlin_callback_inputs"],
        serde_json::json!(["First", "Second"])
    );
    assert_eq!(call_sites(&result), vec![site(".run()", ".draw()", "L3")]);
}

#[test]
fn quoted_class_matches_unquoted_callback_input_when_added() {
    let (_, edges) = matches_full_build(
        &[(
            "Dispatch.kt",
            "import model.Widget\nclass Dispatch {\n    fun draw(text: String) {}\n    fun run(draw: (Widget) -> Unit) { draw(\"hello\") }\n}\n",
        )],
        &[&[("Types.kt", Some("package model\nclass `Widget`\n"))]],
    );
    assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 1);
}
