// Adapted from Graphify 0.9.126 (36ec4911, #5249), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_csharp_enclosing_nested_types.py
//! C#: a simple type name resolves against the nested types of the
//! enclosing types, innermost first and before any namespace or `using`
//! alias. A sibling nested base is no longer a sourceless placeholder, so
//! inherited fields, `this.M()` and `base.M()` bind through it. Partial
//! halves that both resolve a base keep one edge, and a C# `new X()` is
//! kept even when the caller's signature already references X.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    if let Some(list) = result.get("failed_sources").and_then(Value::as_array) {
        assert!(list.is_empty(), "failed_sources: {list:?}");
    }
    result
}

fn edges(result: &Value) -> &Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
}

fn node(result: &Value, label: &str, file: &str, line: u32) -> String {
    let location = format!("L{line}");
    let hits = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["label"] == label
                && n["source_file"]
                    .as_str()
                    .and_then(|s| Path::new(s).file_name())
                    .is_some_and(|name| name == file)
                && n["source_location"] == location.as_str()
        })
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "{label} {file} {line} {hits:?}");
    hits[0].clone()
}

fn targets(result: &Value, source: &str, relation: &str) -> BTreeSet<String> {
    edges(result)
        .iter()
        .filter(|e| e["source"] == source && e["relation"] == relation)
        .filter_map(|e| e["target"].as_str().map(str::to_string))
        .collect()
}

fn one(id: String) -> BTreeSet<String> {
    BTreeSet::from([id])
}

const SIBLING_SAME_FILE: &str = r#"namespace Demo
{
    public static partial class Outer
    {
        public class Base { protected Store _store; }
        public class Derived : Base { public bool Save() { return this._store.Write(); } }
        public class Store { public bool Write() { return true; } }
    }
}
"#;

#[test]
fn sibling_nested_base_resolves_and_inherited_field_is_typed() {
    let r = run(&[("A.cs", SIBLING_SAME_FILE)]);
    let derived = node(&r, "Derived", "A.cs", 6);
    assert_eq!(
        targets(&r, &derived, "inherits"),
        one(node(&r, "Base", "A.cs", 5))
    );
    let save = node(&r, ".Save()", "A.cs", 6);
    assert!(targets(&r, &save, "calls").contains(&node(&r, ".Write()", "A.cs", 7)));
}

#[test]
fn sibling_nested_base_in_another_file() {
    let r = run(&[
        (
            "A.cs",
            r#"namespace Demo
{
    public static partial class Outer
    {
        public class Base { protected Store _store; }
        public class Store { public bool Write() { return true; } }
    }
}
"#,
        ),
        (
            "B.cs",
            r#"namespace Demo
{
    public static partial class Outer
    {
        public class Derived : Base { public bool Save() { return _store.Write(); } }
    }
}
"#,
        ),
    ]);
    let derived = node(&r, "Derived", "B.cs", 5);
    assert_eq!(
        targets(&r, &derived, "inherits"),
        one(node(&r, "Base", "A.cs", 5))
    );
    let save = node(&r, ".Save()", "B.cs", 5);
    assert!(targets(&r, &save, "calls").contains(&node(&r, ".Write()", "A.cs", 6)));
}

#[test]
fn this_and_base_calls_through_sibling_nested_base() {
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Outer
    {
        public class Base { public virtual bool Helper() { return true; } public bool Ping() { return true; } }
        public class Derived : Base
        {
            public bool A() { return this.Ping(); }
            public override bool Helper() { return base.Helper(); }
        }
    }
}
"#,
    )]);
    let base_helper = node(&r, ".Helper()", "A.cs", 5);
    let ping = node(&r, ".Ping()", "A.cs", 5);
    assert!(targets(&r, &node(&r, ".A()", "A.cs", 8), "calls").contains(&ping));
    assert!(targets(&r, &node(&r, ".Helper()", "A.cs", 9), "calls").contains(&base_helper));
}

#[test]
fn enclosing_nested_type_shadows_namespace_type() {
    // C# looks in the enclosing types before the namespace: `Store` inside
    // `Outer` is `Outer.Store`, not the namespace-level `Demo.Store`.
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Store { public bool Write() { return false; } }
    public class Outer
    {
        public class Store { public bool Write() { return true; } }
        public class Base { protected Store _store; }
        public class Derived : Base { public bool Save() { return _store.Write(); } }
    }
}
"#,
    )]);
    let calls = targets(&r, &node(&r, ".Save()", "A.cs", 8), "calls");
    assert!(calls.contains(&node(&r, ".Write()", "A.cs", 6)));
    assert!(!calls.contains(&node(&r, ".Write()", "A.cs", 3)));
}

#[test]
fn same_named_sibling_bases_under_two_owners() {
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Left
    {
        public class Base { public bool Ping() { return true; } }
        public class Derived : Base { public bool A() { return this.Ping(); } }
    }
    public class Right
    {
        public class Base { public bool Ping() { return false; } }
        public class Derived : Base { public bool B() { return this.Ping(); } }
    }
}
"#,
    )]);
    assert_eq!(
        targets(&r, &node(&r, "Derived", "A.cs", 6), "inherits"),
        one(node(&r, "Base", "A.cs", 5))
    );
    assert_eq!(
        targets(&r, &node(&r, "Derived", "A.cs", 11), "inherits"),
        one(node(&r, "Base", "A.cs", 10))
    );
    assert!(
        targets(&r, &node(&r, ".A()", "A.cs", 6), "calls")
            .contains(&node(&r, ".Ping()", "A.cs", 5))
    );
    assert!(
        targets(&r, &node(&r, ".B()", "A.cs", 11), "calls")
            .contains(&node(&r, ".Ping()", "A.cs", 10))
    );
}

#[test]
fn nested_type_inherited_by_the_enclosing_type() {
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class OuterBase
    {
        public class Base { public bool Ping() { return true; } }
    }
    public class Outer : OuterBase
    {
        public class Derived : Base { public bool A() { return this.Ping(); } }
    }
}
"#,
    )]);
    assert_eq!(
        targets(&r, &node(&r, "Derived", "A.cs", 9), "inherits"),
        one(node(&r, "Base", "A.cs", 5))
    );
}

#[test]
fn sibling_two_levels_up() {
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Outer
    {
        public class Base { public bool Ping() { return true; } }
        public class Mid
        {
            public class Derived : Base { public bool A() { return this.Ping(); } }
        }
    }
}
"#,
    )]);
    assert_eq!(
        targets(&r, &node(&r, "Derived", "A.cs", 8), "inherits"),
        one(node(&r, "Base", "A.cs", 5))
    );
    assert!(
        targets(&r, &node(&r, ".A()", "A.cs", 8), "calls")
            .contains(&node(&r, ".Ping()", "A.cs", 5))
    );
}

#[test]
fn field_of_out_of_corpus_base_is_not_guessed() {
    // The base is declared outside the corpus, so `_store` may be declared
    // there with any type: no edge to the in-corpus `Store`.
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Derived : External.Base
    {
        public bool Save() { return _store.Write(); }
    }
    public class Store { public bool Write() { return true; } }
}
"#,
    )]);
    assert!(targets(&r, &node(&r, ".Save()", "A.cs", 5), "calls").is_empty());
}

#[test]
fn partial_halves_that_both_resolve_the_base_keep_one_edge() {
    let half = r#"using static App.Agents;
namespace App
{
    public static partial class Agents
    {
        public partial class Derived : Base { public void MEMBER() {} }
    }
}
"#;
    let da = half.replace("MEMBER", "One");
    let db = half.replace("MEMBER", "Two");
    let r = run(&[
        (
            "Base.cs",
            r#"namespace App
{
    public static partial class Agents
    {
        public class Base { public virtual void Init() {} }
    }
}
"#,
        ),
        ("DA.cs", &da),
        ("DB.cs", &db),
    ]);
    let derived = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["label"] == "Derived" && n["source_file"].as_str().is_some_and(|s| !s.is_empty())
        })
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(derived.len(), 1, "{derived:?}");
    let derived = derived.into_iter().next().unwrap();
    let inherits = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "inherits" && e["source"] == derived.as_str())
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(inherits, vec![node(&r, "Base", "Base.cs", 5)]);
}

#[test]
fn factory_returning_its_own_nested_type_keeps_the_construction() {
    // The factory names `Ticket` as its return type (a `references` edge to
    // the now-resolved nested type) and also builds one with `new
    // Ticket(...)`. The reference must not stand in for the call or its
    // constructor.
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Service
    {
        private class Ticket
        {
            public static Ticket Create() { return new Ticket(1); }
            private Ticket(int id) { }
        }
    }
}
"#,
    )]);
    let create = node(&r, ".Create()", "A.cs", 7);
    let ticket = node(&r, "Ticket", "A.cs", 5);
    assert!(targets(&r, &create, "references").contains(&ticket));
    let calls = targets(&r, &create, "calls");
    assert!(calls.contains(&ticket), "{calls:?}");
    assert!(
        calls.contains(&node(&r, ".Ticket()", "A.cs", 8)),
        "{calls:?}"
    );
}

#[test]
fn construction_of_a_type_named_in_the_signature() {
    // Same shape without nesting: a method returning `Ticket` that builds
    // one.
    let r = run(&[
        (
            "A.cs",
            r#"namespace Demo
{
    public class Service
    {
        public Ticket Make() { return new Ticket(1); }
    }
}
"#,
        ),
        (
            "B.cs",
            r#"namespace Demo
{
    public class Ticket
    {
        public Ticket(int id) { }
    }
}
"#,
        ),
    ]);
    let make = node(&r, ".Make()", "A.cs", 5);
    let calls = targets(&r, &make, "calls");
    assert!(calls.contains(&node(&r, "Ticket", "B.cs", 3)), "{calls:?}");
    assert!(
        calls.contains(&node(&r, ".Ticket()", "B.cs", 5)),
        "{calls:?}"
    );
}

#[test]
fn field_type_names_the_types_own_nested_type_first() {
    // Inside `Inner`, `Node` is `Inner.Node`, not the outer `Outer.Node`.
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Outer
    {
        public class Node { }
        public class Inner
        {
            public class Node { }
            private Node _head;
        }
    }
}
"#,
    )]);
    let refs = targets(&r, &node(&r, "Inner", "A.cs", 6), "references");
    assert!(refs.contains(&node(&r, "Node", "A.cs", 8)), "{refs:?}");
    assert!(!refs.contains(&node(&r, "Node", "A.cs", 5)), "{refs:?}");
}

#[test]
fn enclosing_nested_type_wins_over_using_alias() {
    // A `using` alias belongs to the namespace lookup, which comes after the
    // enclosing types.
    let r = run(&[(
        "A.cs",
        r#"using Store = Other.Remote;
namespace Demo
{
    public class Outer
    {
        public class Store { public bool Write() { return true; } }
        public class Derived
        {
            private Store _s;
            public bool Save() { return _s.Write(); }
        }
    }
}
namespace Other { public class Remote { public bool Write() { return false; } } }
"#,
    )]);
    let calls = targets(&r, &node(&r, ".Save()", "A.cs", 10), "calls");
    assert!(
        calls.contains(&node(&r, ".Write()", "A.cs", 6)),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&node(&r, ".Write()", "A.cs", 14)),
        "{calls:?}"
    );
}

#[test]
fn out_of_corpus_base_does_not_hide_outer_nested_types() {
    let r = run(&[(
        "A.cs",
        r#"namespace Demo
{
    public class Outer
    {
        public class Store { }
        public class Inner : External.Base
        {
            public Store Get() { return null; }
        }
    }
}
"#,
    )]);
    let get = node(&r, ".Get()", "A.cs", 8);
    assert!(targets(&r, &get, "references").contains(&node(&r, "Store", "A.cs", 5)));
}
