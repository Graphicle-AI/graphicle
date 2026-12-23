// Adapted from Graphify 0.9.132 (65b98ea8, #6118), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_overload_ids.py
//! Kotlin overloads of one class keep a node each: the first declaration
//! keeps the plain id, each other signature gets a salted one, and a
//! same-file call picks the overload its arguments fit (count, defaults,
//! trailing lambda, spread, named arguments, literal types, companion
//! scope).
mod compat132;
use compat132::*;
use serde_json::Value;
use std::collections::BTreeSet;

fn run(name: &str, text: &str) -> Value {
    Corpus::new().run(&[(name, text)])
}

fn methods(result: &Value, label: &str) -> Vec<Value> {
    let mut found = labelled(result, label)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    found.sort_by_key(|n| {
        n["source_location"]
            .as_str()
            .unwrap_or("L0")
            .trim_start_matches('L')
            .parse::<u64>()
            .unwrap_or(0)
    });
    found
}

fn id(n: &Value) -> String {
    n["id"].as_str().unwrap().to_string()
}

fn calls3(result: &Value) -> BTreeSet<(String, String, String)> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn calls(result: &Value) -> BTreeSet<(String, String)> {
    calls3(result).into_iter().map(|(s, t, _)| (s, t)).collect()
}

fn has(calls: &BTreeSet<(String, String)>, s: &Value, t: &Value) -> bool {
    calls.contains(&(id(s), id(t)))
}

fn targets(result: &Value, from: &Value) -> BTreeSet<String> {
    calls(result)
        .into_iter()
        .filter(|(s, _)| *s == id(from))
        .map(|(_, t)| t)
        .collect()
}

const WRITER: &str = "package demo\nclass Writer {\n    fun update(a: String, b: Int) { update(a, b, true) }\n    fun update(a: String, b: Int, c: Boolean) { notifyUser() }\n    fun notifyUser() {}\n}\n";

const RUNNER: &str = "package demo\nclass Runner {\n    fun run(a: Int) { run(a) { } }\n    fun run(a: Int, block: () -> Unit) { block() }\n    fun log(level: Int, message: String = \"\", tag: String = \"\") {}\n    fun log(message: String) {}\n    fun many(vararg xs: Int) {}\n    fun many() {}\n    fun caller() { log(1, \"x\"); many(1, 2, 3) }\n}\n";

#[test]
fn overloads_keep_a_node_each() {
    let r = run("Writer.kt", WRITER);
    let m = methods(&r, ".update()");
    let (two, three) = (&m[0], &m[1]);
    assert_eq!(two["id"], "writer_writer_update");
    assert_eq!(two["source_location"], "L3");
    assert_ne!(three["id"], two["id"]);
    assert_eq!(three["source_location"], "L4");
    assert_eq!(two["metadata"]["arity"], 2);
    assert_eq!(three["metadata"]["arity"], 3);
    let method_targets = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "method" && e["source"] == "writer_writer")
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert!(method_targets.contains(&id(two)) && method_targets.contains(&id(three)));
}

#[test]
fn delegation_is_not_recursion() {
    let r = run("Writer.kt", WRITER);
    let m = methods(&r, ".update()");
    let notify = &methods(&r, ".notifyUser()")[0];
    let c = calls3(&r);
    assert!(c.contains(&(id(&m[0]), id(&m[1]), "L3".into())), "{c:?}");
    assert!(c.contains(&(id(&m[1]), id(notify), "L4".into())), "{c:?}");
    assert!(!c.iter().any(|(s, t, _)| s == t), "{c:?}");
}

#[test]
fn argument_count_picks_the_overload() {
    let r = run("Runner.kt", RUNNER);
    let run_m = methods(&r, ".run()");
    let log = methods(&r, ".log()");
    let many = methods(&r, ".many()");
    let caller = &methods(&r, ".caller()")[0];
    assert_eq!(log[0]["metadata"]["min_arity"], 1);
    assert_eq!(many[0]["metadata"]["variadic"], true);
    let c = calls(&r);
    // A trailing lambda is an argument.
    assert!(has(&c, &run_m[0], &run_m[1]), "{c:?}");
    assert!(!has(&c, &run_m[0], &run_m[0]), "{c:?}");
    // Default parameters make `log(1, "x")` fit only the three-parameter one.
    assert!(has(&c, caller, &log[0]), "{c:?}");
    assert!(!has(&c, caller, &log[1]), "{c:?}");
    assert!(has(&c, caller, &many[0]), "{c:?}");
    assert!(!has(&c, caller, &many[1]), "{c:?}");
}

#[test]
fn extension_overloads_differ_by_receiver() {
    let r = run(
        "Greeter.kt",
        "package demo\nclass Greeter {\n    fun String.greet() { first() }\n    fun Int.greet() { second() }\n    fun first() {}\n    fun second() {}\n}\n",
    );
    let m = methods(&r, ".greet()");
    assert_ne!(m[0]["id"], m[1]["id"]);
    let c = calls3(&r);
    assert!(
        c.contains(&(id(&m[0]), "greeter_greeter_first".into(), "L3".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&(id(&m[1]), "greeter_greeter_second".into(), "L4".into())),
        "{c:?}"
    );
}

#[test]
fn spread_and_default_calls_pick_a_fitting_overload() {
    let r = run(
        "Picker.kt",
        "package demo\nclass Picker {\n    fun many() {}\n    fun many(vararg xs: Int) {}\n    fun pad(a: Int, b: Int) {}\n    fun pad(a: Int, b: Int = 0, c: Int = 0) {}\n    fun caller(items: IntArray) { many(*items); pad(1) }\n}\n",
    );
    let many = methods(&r, ".many()");
    let pad = methods(&r, ".pad()");
    let caller = &methods(&r, ".caller()")[0];
    let c = calls(&r);
    // `*items` can only fill a vararg parameter.
    assert!(has(&c, caller, &many[1]), "{c:?}");
    assert!(!has(&c, caller, &many[0]), "{c:?}");
    // `pad(1)` fits only the overload whose later parameters have defaults.
    assert!(has(&c, caller, &pad[1]), "{c:?}");
    assert!(!has(&c, caller, &pad[0]), "{c:?}");
}

#[test]
fn companion_member_with_the_same_signature_keeps_its_own_node() {
    let r = run(
        "Cache.kt",
        "package demo\nclass Cache {\n    fun clear() { flush() }\n    fun flush() {}\n    companion object {\n        fun clear() { reset() }\n        fun reset() {}\n    }\n}\n",
    );
    let clear = methods(&r, ".clear()");
    let reset = &methods(&r, ".reset()")[0];
    let flush = &methods(&r, ".flush()")[0];
    assert_ne!(clear[0]["id"], clear[1]["id"]);
    let c = calls(&r);
    assert!(has(&c, &clear[1], reset), "{c:?}");
    assert!(has(&c, &clear[0], flush), "{c:?}");
}

#[test]
fn curried_call_counts_only_its_own_arguments() {
    let r = run(
        "Curry.kt",
        "package demo\nclass Curry {\n    fun f(a: Int): (Int) -> Int = { it + a }\n    fun f(a: Int, b: Int): (Int) -> Int = { it + a + b }\n    fun caller() { f(1)(2) }\n}\n",
    );
    let f = methods(&r, ".f()");
    let caller = &methods(&r, ".caller()")[0];
    let c = calls(&r);
    // `(2)` goes to the lambda `f(1)` returns, so `f` gets one argument.
    assert!(has(&c, caller, &f[0]), "{c:?}");
    assert!(!has(&c, caller, &f[1]), "{c:?}");
}

#[test]
fn calls_bind_to_the_function_in_their_own_scope() {
    let r = run(
        "Store.kt",
        "package demo\nclass Store {\n    fun load(key: String) { save(key) }\n    fun save(key: String) {}\n    companion object {\n        fun save(name: String) {}\n        fun boot() { save(\"x\") }\n    }\n}\n",
    );
    let save = methods(&r, ".save()");
    let load = &methods(&r, ".load()")[0];
    let boot = &methods(&r, ".boot()")[0];
    let c = calls(&r);
    assert!(has(&c, load, &save[0]), "{c:?}");
    assert!(has(&c, boot, &save[1]), "{c:?}");
    assert!(!has(&c, boot, &save[0]), "{c:?}");
}

#[test]
fn spread_call_in_the_class_prefers_the_class_vararg() {
    let r = run(
        "Batch.kt",
        "package demo\nclass Batch {\n    companion object {\n        fun many(vararg xs: Int) {}\n    }\n    fun many(vararg xs: Int, flag: Boolean = false) {}\n    fun many(a: Int, b: Int) {}\n    fun caller(items: IntArray) { many(*items) }\n}\n",
    );
    let many = methods(&r, ".many()");
    let caller = &methods(&r, ".caller()")[0];
    let c = calls(&r);
    assert!(has(&c, caller, &many[1]), "{c:?}");
    assert!(!has(&c, caller, &many[0]), "{c:?}");
}

#[test]
fn literal_argument_types_pick_a_same_arity_overload() {
    let r = run(
        "Show.kt",
        "package demo\nclass Show {\n    fun show(n: Int) {}\n    fun show(s: String) {}\n    fun show(b: Boolean, tag: String?) {}\n    fun show(n: Long, tag: String?) {}\n    fun caller(x: Int) { show(\"hi\"); show(1); show(2L, null) }\n    fun other(x: Int) { show(x) }\n}\n",
    );
    let show = methods(&r, ".show()");
    let caller = &methods(&r, ".caller()")[0];
    let other = &methods(&r, ".other()")[0];
    let t = targets(&r, caller);
    assert!(t.contains(&id(&show[1])), "{t:?}");
    assert!(t.contains(&id(&show[3])), "{t:?}");
    assert!(!t.contains(&id(&show[2])), "{t:?}");
    assert!(t.contains(&id(&show[0])), "{t:?}");
    // `show(x)` has no literal to go by, so the first that fits stands in.
    assert_eq!(targets(&r, other), BTreeSet::from([id(&show[0])]));
}

#[test]
fn integer_literal_skips_an_overload_too_narrow_for_it() {
    let r = run(
        "Pick.kt",
        "package demo\nclass Pick {\n    fun pick(b: Byte) {}\n    fun pick(n: Long) {}\n    fun big() { pick(1000) }\n    fun huge() { pick(3_000_000_000) }\n}\n",
    );
    let pick = methods(&r, ".pick()");
    let big = &methods(&r, ".big()")[0];
    let huge = &methods(&r, ".huge()")[0];
    let c = calls(&r);
    assert!(has(&c, big, &pick[1]), "{c:?}");
    assert!(!has(&c, big, &pick[0]), "{c:?}");
    assert!(has(&c, huge, &pick[1]), "{c:?}");
    assert!(!has(&c, huge, &pick[0]), "{c:?}");
}

#[test]
fn negative_integer_literal_skips_an_overload_too_narrow_for_it() {
    let r = run(
        "Pick.kt",
        "package demo\nclass Pick {\n    fun pick(b: Byte) {}\n    fun pick(n: Long) {}\n    fun small() { pick(-100) }\n    fun big() { pick(-1000) }\n    fun hex() { pick(-0x7FFF) }\n}\n",
    );
    let pick = methods(&r, ".pick()");
    let small = &methods(&r, ".small()")[0];
    let big = &methods(&r, ".big()")[0];
    let hex = &methods(&r, ".hex()")[0];
    let c = calls(&r);
    assert!(has(&c, small, &pick[0]), "{c:?}");
    assert!(has(&c, big, &pick[1]), "{c:?}");
    assert!(!has(&c, big, &pick[0]), "{c:?}");
    assert!(has(&c, hex, &pick[1]), "{c:?}");
    assert!(!has(&c, hex, &pick[0]), "{c:?}");
}

#[test]
fn spread_call_with_a_named_argument_needs_that_parameter() {
    let r = run(
        "Batch.kt",
        "package demo\nclass Batch {\n    fun many(vararg xs: Int) {}\n    fun many(vararg xs: Int, flag: Boolean) {}\n    fun caller(items: IntArray) { many(*items, flag = true) }\n}\n",
    );
    let many = methods(&r, ".many()");
    let caller = &methods(&r, ".caller()")[0];
    let c = calls(&r);
    assert!(has(&c, caller, &many[1]), "{c:?}");
    assert!(!has(&c, caller, &many[0]), "{c:?}");
}

#[test]
fn a_defaulted_parameter_cannot_be_skipped_positionally() {
    let r = run(
        "Fmt.kt",
        "package demo\nclass Fmt {\n    fun fmt(width: Int = 0, text: String) {}\n    fun fmt(text: String) {}\n    fun caller(s: String) { fmt(s) }\n    fun named(s: String) { fmt(text = s) }\n}\n",
    );
    let fmt = methods(&r, ".fmt()");
    let caller = &methods(&r, ".caller()")[0];
    let named = &methods(&r, ".named()")[0];
    let c = calls(&r);
    assert!(has(&c, caller, &fmt[1]), "{c:?}");
    assert!(!has(&c, caller, &fmt[0]), "{c:?}");
    // Both fit `fmt(text = s)`; the first declared stands in.
    assert!(has(&c, named, &fmt[0]), "{c:?}");
}

#[test]
fn named_argument_literal_types_pick_the_overload() {
    let r = run(
        "Opt.kt",
        "package demo\nclass Opt {\n    fun put(level: Int) {}\n    fun put(name: String) {}\n    fun put(flag: Boolean) {}\n    fun caller() { put(name = \"x\"); put(flag = true) }\n}\n",
    );
    let put = methods(&r, ".put()");
    let caller = &methods(&r, ".caller()")[0];
    assert_eq!(
        targets(&r, caller),
        BTreeSet::from([id(&put[1]), id(&put[2])])
    );
}

#[test]
fn spread_call_named_argument_type_picks_the_overload() {
    let r = run(
        "Batch.kt",
        "package demo\nclass Batch {\n    fun many(vararg xs: Int, flag: Int) {}\n    fun many(vararg xs: Int, flag: Boolean) {}\n    fun caller(items: IntArray) { many(*items, flag = true) }\n}\n",
    );
    let many = methods(&r, ".many()");
    let caller = &methods(&r, ".caller()")[0];
    assert_eq!(targets(&r, caller), BTreeSet::from([id(&many[1])]));
}

#[test]
fn positional_argument_after_named_one_takes_the_next_parameter() {
    let r = run(
        "Pair.kt",
        "package demo\nclass Pair {\n    fun put(key: Int, value: String) {}\n    fun put(key: Int, value: Boolean) {}\n    fun caller() { put(key = 1, true) }\n}\n",
    );
    let put = methods(&r, ".put()");
    let caller = &methods(&r, ".caller()")[0];
    assert_eq!(targets(&r, caller), BTreeSet::from([id(&put[1])]));
}

#[test]
fn trailing_lambda_skips_an_overload_whose_last_parameter_is_not_a_function() {
    let r = run(
        "Proc.kt",
        "package demo\nclass Proc {\n    fun process(n: Int) {}\n    fun process(block: () -> Unit) {}\n    fun caller() { process { } }\n}\n",
    );
    let process = methods(&r, ".process()");
    let caller = &methods(&r, ".caller()")[0];
    let c = calls(&r);
    assert!(has(&c, caller, &process[1]), "{c:?}");
    assert!(!has(&c, caller, &process[0]), "{c:?}");
}

// An enum constant and a method whose names differ only by case share an
// id. The method then takes the constant's node, but a second overload is
// still an overload: it keeps a node of its own, as upstream's does.
#[test]
fn an_overload_after_an_enum_constant_of_the_same_id_keeps_its_node() {
    let c = Corpus::new();
    let result = c.run(&[(
        "Op.kt",
        "package demo\nenum class Op {\n    SUB, ADD;\n    fun add(a: Int) {}\n    fun add(a: Int, b: Int) { note() }\n    fun note() {}\n}\n",
    )]);
    let add = node(&result, ".add()");
    assert_eq!(add["source_location"], "L5");
    assert_eq!(add["metadata"]["arity"], 2);
    let id = add["id"].as_str().unwrap();
    assert_ne!(id, id_of(&result, "ADD"));
    assert!(targets_from(&result, id, "calls").contains(".note()"));
}
