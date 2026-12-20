// Adapted from Graphify 0.9.131 (d7491b00, #6106), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_chained_recursion.py
//! Kotlin: in `fun value() = active().value()` the callee's name alone no
//! longer proves recursion when `active()` returns another type. A factory
//! that returns the caller's own class (`this`, `this@Owner`, a declared
//! return type, a local alias of it) keeps the self-call; an overloaded or
//! ambiguous factory fails closed.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Pairs = BTreeSet<(String, String)>;

fn run(root: &Path, files: &[(&str, String)]) -> Value {
    let paths: Vec<_> = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    let cache = tempfile::tempdir().unwrap();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn extract_files(files: &[(&str, String)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    run(&root, files)
}

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn labels(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// `(owner.method, owner.method)` for every call between methods.
fn method_calls(result: &Value) -> Pairs {
    let labels = labels(result);
    let methods: BTreeMap<String, String> = edges(result)
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            let source = e["source"].as_str().unwrap();
            let target = e["target"].as_str().unwrap();
            (
                target.to_string(),
                format!("{}{}", labels[source], labels[target]),
            )
        })
        .collect();
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| {
            Some((
                methods.get(e["source"].as_str()?)?.clone(),
                methods.get(e["target"].as_str()?)?.clone(),
            ))
        })
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Pairs {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

const PROVIDER: &str = "package demo\nclass Provider {\n    fun value(): Int = 1\n}\n";

#[test]
fn foreign_call_result_does_not_prove_recursion() {
    for receiver in [
        "active()",
        "(active())",
        "active()!!",
        "((active())!!)",
        "this.active()!!",
    ] {
        let result = extract_files(&[
            ("Provider.kt", PROVIDER.to_string()),
            (
                "Router.kt",
                format!(
                    "package demo
class Router {{
    private fun active(): Provider = Provider()
    fun value(): Int = {receiver}.value()
    fun unknown(): Int = external().unknown()
}}
"
                ),
            ),
        ]);
        assert_eq!(
            method_calls(&result),
            pairs(&[("Router.value()", "Router.active()")]),
            "{receiver}"
        );
    }
}

#[test]
fn recursion_through_the_current_instance_is_preserved() {
    for factory in [
        "current(): Router = this",
        "current() = this",
        "current() = (this)",
        "current() = this@Router",
        "current() = ((/* owner */ this@Router))",
    ] {
        for extra in ["", "class Other {\n    fun current() = this\n}\n"] {
            let result = extract_files(&[(
                "Router.kt",
                format!(
                    "package demo
class Router {{
    fun countdown(n: Int): Int = if (n <= 0) 0 else countdown(n - 1)
    fun explicit(n: Int): Int = if (n <= 0) 0 else this.explicit(n - 1)
    fun {factory}
    fun retry(n: Int): Int = if (n <= 0) 0 else current().retry(n - 1)
    fun again(n: Int): Int = if (n <= 0) 0 else this.current().again(n - 1)
    fun wrapped(n: Int): Int = if (n <= 0) 0 else (current()!!).wrapped(n - 1)
}}
{extra}"
                ),
            )]);
            let calls = method_calls(&result);
            let recursive: BTreeSet<String> = calls
                .iter()
                .filter(|(a, b)| a == b)
                .map(|(a, _)| a.clone())
                .collect();
            let expected: BTreeSet<String> = [
                "Router.countdown()",
                "Router.explicit()",
                "Router.retry()",
                "Router.again()",
                "Router.wrapped()",
            ]
            .into_iter()
            .map(str::to_string)
            .collect();
            assert_eq!(recursive, expected, "{factory} / {extra:?}");
            for caller in ["Router.retry()", "Router.again()", "Router.wrapped()"] {
                assert!(
                    calls.contains(&(caller.to_string(), "Router.current()".to_string())),
                    "{factory} / {extra:?}: {caller}"
                );
            }
        }
    }
}

#[test]
fn other_receivers_do_not_prove_recursion() {
    for factory in ["current() = (this@Outer)", "Outer.current() = (this)"] {
        let result = extract_files(&[
            (
                "Provider.kt",
                "package demo\nopen class Provider {\n    fun value(): Int = 1\n}\n".to_string(),
            ),
            (
                "Router.kt",
                format!(
                    "package demo
class Outer : Provider() {{
    inner class Router {{
        fun {factory}
        fun value(): Int = current().value()
    }}
}}
"
                ),
            ),
        ]);
        assert_eq!(
            method_calls(&result),
            pairs(&[("Router.value()", "Router.current()")]),
            "{factory}"
        );
    }
}

#[test]
fn delegating_to_an_overloaded_factory_is_not_recursion() {
    for receiver in ["value(index())", "this.value(index())", "(value(index()))"] {
        let result = extract_files(&[
            ("Provider.kt", PROVIDER.to_string()),
            (
                "Router.kt",
                format!(
                    "package demo
class Router {{
    fun value(): Int = {receiver}.value()
    fun value(n: Int): Provider = Provider()
    fun index(): Int = 0
}}
"
                ),
            ),
        ]);
        // value(Int) shares the caller's id: calls in the argument stay,
        // the self-call does not.
        assert_eq!(
            method_calls(&result),
            pairs(&[("Router.value()", "Router.index()")]),
            "{receiver}"
        );
    }
}

#[test]
fn overloaded_factory_does_not_prove_recursion() {
    let result = extract_files(&[
        ("Provider.kt", PROVIDER.to_string()),
        (
            "Router.kt",
            "package demo
class Router {
    fun current(): Provider = Provider()
    fun current(index: Int): Router = this
    fun value(): Int = current().value()
}
"
            .to_string(),
        ),
    ]);
    assert!(method_calls(&result).is_empty());
}

#[test]
fn qualified_factory_preserves_same_method_calls() {
    for (owner, factory, receiver) in [
        (
            "object Router",
            "object Registry {\n    fun active(): Router = Router\n}",
            "Registry",
        ),
        (
            "class Router",
            "class Registry {
    companion object {
        fun active(): Router = Router()
    }
}",
            "Registry",
        ),
        (
            "class Router",
            "class Registry {\n    fun active(): Router = Router()\n}",
            "registry",
        ),
    ] {
        let result = extract_files(&[(
            "Router.kt",
            format!(
                "package demo
{owner} {{
    fun value(n: Int, registry: Registry): Int =
        if (n <= 0) 0 else {receiver}.active().value(n - 1, registry)
}}
{factory}
"
            ),
        )]);
        assert_eq!(
            method_calls(&result),
            pairs(&[
                ("Router.value()", "Registry.active()"),
                ("Router.value()", "Router.value()"),
            ]),
            "{owner} / {receiver}"
        );
    }
}

#[test]
fn qualified_factory_needs_an_unambiguous_return_type() {
    for (declarations, parameter, owner) in [
        ("fun active(): Provider = Provider()", "", Some("Registry")),
        (
            "fun active(): Provider = Provider()\n    fun active(n: Int): Router = Router()",
            "",
            None,
        ),
        (
            "fun active(): Router = Router()",
            "Registry: Other",
            Some("Other"),
        ),
    ] {
        let result = extract_files(&[
            ("Provider.kt", PROVIDER.to_string()),
            (
                "Router.kt",
                format!(
                    "package demo
class Router {{
    fun active(): Router = this
    fun value({parameter}): Int = Registry.active().value()
}}
object Registry {{
    {declarations}
}}
class Other {{
    fun active(): Provider = Provider()
}}
"
                ),
            ),
        ]);
        let expected = match owner {
            Some(owner) => {
                let target = format!("{owner}.active()");
                pairs(&[("Router.value()", target.as_str())])
            }
            None => Pairs::new(),
        };
        assert_eq!(
            method_calls(&result),
            expected,
            "{declarations} / {parameter}"
        );
    }
}

#[test]
fn local_alias_preserves_recursion_and_return_reference() {
    for (target, owner) in [
        ("Router", "Router"),
        ("Next", "Router"),
        ("Router?", "Router"),
        ("Router<Int>", "Router<T>"),
    ] {
        let expression = if owner == "Router<T>" {
            "Router<Int>()"
        } else {
            "this"
        };
        let receiver = if target.ends_with('?') {
            "current()!!"
        } else {
            "current()"
        };
        let next_alias = if target == "Next" {
            "typealias Next = Router"
        } else {
            ""
        };
        let result = extract_files(&[(
            "Router.kt",
            format!(
                "package demo
typealias Local = {target}
class {owner} {{
    fun current(): Local = {expression}
    fun retry(n: Int): Int = if (n <= 0) 0 else {receiver}.retry(n - 1)
}}
{next_alias}
"
            ),
        )]);
        assert_eq!(
            method_calls(&result),
            pairs(&[
                ("Router.retry()", "Router.current()"),
                ("Router.retry()", "Router.retry()"),
            ]),
            "{target}"
        );
        let labels = labels(&result);
        assert!(
            edges(&result).iter().any(|e| {
                e["context"] == "return_type"
                    && e["target"]
                        .as_str()
                        .is_some_and(|t| labels.get(t).map(String::as_str) == Some("Local"))
            }),
            "{target}"
        );
    }
}

#[test]
fn qualified_factory_returning_an_alias() {
    for (target, recursive) in [("Router", true), ("other.Router", false), ("Local", false)] {
        let expression = if recursive { "Router" } else { "TODO()" };
        let result = extract_files(&[(
            "Router.kt",
            format!(
                "package demo
object Router {{
    fun value(): Int = Registry.active().value()
}}
object Registry {{
    fun active(): Local = {expression}
}}
typealias Local = {target}
"
            ),
        )]);
        let calls = method_calls(&result);
        assert!(
            calls.contains(&("Router.value()".into(), "Registry.active()".into())),
            "{target}"
        );
        assert_eq!(
            calls.contains(&("Router.value()".into(), "Router.value()".into())),
            recursive,
            "{target}"
        );
    }
}
