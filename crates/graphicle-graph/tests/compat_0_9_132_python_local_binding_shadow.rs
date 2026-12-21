// Adapted from Graphify 0.9.132 (d6a3ba76, #6166), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_local_binding_shadow.py
//! A name a Python function binds itself (`with ... as`, `except ... as`,
//! `match` captures, a function-local import) is a local value, not an
//! indirect call to a same-named module function; a nested `def` of the
//! name binds the nested function.
mod compat132;
use compat132::*;
use std::collections::BTreeSet;

const CONTROL: &str = "\n\ndef control():\n    return target\n";

fn extract(body: &str) -> (BTreeSet<(String, String)>, BTreeSet<String>) {
    let c = Corpus::new();
    let result = c.run(&[("m.py", &format!("def target():\n    return 1\n\n\n{body}"))]);
    let ids = nodes(&result)
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    (id_pairs(&result, "indirect_call"), ids)
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn locally_bound_name_is_not_an_indirect_call() {
    for body in [
        "def user(path):\n    with open(path) as target:\n        return target\n",
        "def user(a, b):\n    with a as x, b as (target, y):\n        return target\n",
        "def user():\n    try:\n        pass\n    except ValueError as target:\n        return target\n",
        "def user():\n    try:\n        pass\n    except* ValueError as target:\n        return target\n",
        "def user(v):\n    match v:\n        case {'k': target}:\n            return target\n",
        "def user(v):\n    match v:\n        case {**target}:\n            return target\n",
        "def user(v):\n    match v:\n        case [first, *target]:\n            return target\n",
        "def user(v):\n    match v:\n        case Point(x=target):\n            return target\n",
        "def user(v):\n    match v:\n        case Point(target):\n            return target\n",
        "def user(v):\n    match v:\n        case [*_] as target:\n            return target\n",
        "def user(v):\n    match v:\n        case target:\n            return target\n",
        "def user():\n    import os as target\n    return target\n",
        "def user(items):\n    from functools import reduce as target\n    return sorted(items, key=target)\n",
    ] {
        let (edges, ids) = extract(&format!("{body}{CONTROL}"));
        assert!(ids.contains("m_user"), "{body}");
        assert!(
            edges.contains(&pair("m_control", "m_target")),
            "positive control: {body} {edges:?}"
        );
        assert!(
            !edges.contains(&pair("m_user", "m_target")),
            "{body} {edges:?}"
        );
    }
}

#[test]
fn nested_def_resolves_to_the_nested_function() {
    let (edges, _) =
        extract("def user():\n    def target():\n        return 2\n    return target\n");
    assert!(
        edges.contains(&pair("m_user", "m_user_target")),
        "{edges:?}"
    );
    assert!(!edges.contains(&pair("m_user", "m_target")), "{edges:?}");
}

#[test]
fn unbound_name_still_resolves_to_the_module_function() {
    for body in [
        "def user(v):\n    match v:\n        case Color.RED:\n            return target\n",
        "def user(v):\n    match v:\n        case target():\n            return target\n",
        "def user(v):\n    match v:\n        case Point(target=y):\n            return target\n",
        "def user(path):\n    with open(path):\n        return target\n",
        "def user():\n    global target\n    return target\n",
    ] {
        let (edges, _) = extract(body);
        assert!(
            edges.contains(&pair("m_user", "m_target")),
            "{body} {edges:?}"
        );
    }
}
