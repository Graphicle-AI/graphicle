// Adapted from Graphify 0.9.133 (f069ee7c, #6187; dc88d65f, #6254),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_java_enum_members.py,
// tests/test_java_qualified_constructors.py
//! Java: a call on a package-qualified enum constant binds the enum's
//! method, and `new Outer.Inner()` names its own type whatever the
//! declaration order.
mod compat133;
use compat133::*;
use serde_json::Value;

#[test]
fn package_qualified_enum_constant_calls_resolve() {
    let result = run(&[
        (
            "pkg/Status.java",
            "package pkg;\npublic enum Status {\n    OK, ERR;\n    public void log() {}\n}\n",
        ),
        (
            "Main.java",
            "public class Main {\n    public void valid() { pkg.Status.OK.log(); }\n    public void badConst() { pkg.Status.NOPE.log(); }\n    public void badPkg() { nope.Status.OK.log(); }\n}\n",
        ),
    ]);
    assert!(calls(&result, ".valid()", ".log()"));
    assert!(!calls(&result, ".badConst()", ".log()"));
    assert!(!calls(&result, ".badPkg()", ".log()"));
}

/// `(target node, edge)` of every call `.create()` makes.
fn created(files: &[(&str, &str)]) -> Vec<(Value, Value)> {
    let result = run(files);
    edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && label_of(&result, e["source"].as_str().unwrap()) == ".create()"
        })
        .map(|e| {
            let target = nodes(&result)
                .iter()
                .find(|n| n["id"] == e["target"])
                .unwrap()
                .clone();
            (target, e.clone())
        })
        .collect()
}

#[test]
fn qualified_creation_keeps_the_declaring_type() {
    let orders = [
        ["Host", "Example", "Other"],
        ["Host", "Other", "Example"],
        ["Example", "Host", "Other"],
        ["Example", "Other", "Host"],
        ["Other", "Host", "Example"],
        ["Other", "Example", "Host"],
    ];
    for order in orders {
        for dot in [".", "\n.", ".\n", ". ", "./* nested */"] {
            let source = order
                .iter()
                .map(|name| match *name {
                    "Host" => "class Host { static class Base { Base() {} } }".to_string(),
                    "Other" => "class Other { static class Base { Base() {} } }".to_string(),
                    _ => format!(
                        "class Example {{ Host.Base create() {{ return new Host{dot}Base(); }} }}"
                    ),
                })
                .collect::<Vec<_>>()
                .join("\n");
            let found = created(&[("Example.java", &source)]);
            assert_eq!(found.len(), 1, "{order:?} {dot:?}");
            let (target, edge) = &found[0];
            assert_eq!(target["metadata"]["kind"], "constructor");
            let line_of = |text: &str| {
                format!(
                    "L{}",
                    source[..source.find(text).unwrap()].matches('\n').count() + 1
                )
            };
            assert_eq!(target["source_location"], line_of("class Host"));
            assert_eq!(edge["source_location"], line_of("class Example"));
            assert_eq!(edge["confidence"], "EXTRACTED");
        }
    }
}

#[test]
fn missing_owner_cannot_borrow_a_constructor() {
    let found = created(&[(
        "Example.java",
        "\nclass Other { static class Base { Base() {} } }\nclass Example { Object create() { return new Missing.Base(); } }\n",
    )]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn no_explicit_constructor_targets_the_class_even_with_a_same_named_method() {
    let found = created(&[(
        "Example.java",
        "\nclass Host { static class Base { void Base() {} } }\nclass Example { Object create() { return new Host.Base(); } }\n",
    )]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0["metadata"]["type_path"], "Host.Base");
}

#[test]
fn qualified_creation_respects_package_and_type_arguments() {
    for (import, owner) in [("import pkg.Host;", "Host"), ("", "pkg.Host")] {
        let example = format!(
            "{import}\nclass Other {{ static class Base {{ Base() {{}} }} }}\nclass Example {{ Object create() {{ return new {owner}.Base<String>(); }} }}\n"
        );
        let found = created(&[
            (
                "Host.java",
                "package pkg; public class Host { public static class Base<T> { public Base() {} } }",
            ),
            ("Example.java", &example),
        ]);
        assert_eq!(found.len(), 1, "{owner}");
        assert_eq!(found[0].0["source_file"], "Host.java");
        assert_eq!(found[0].0["metadata"]["kind"], "constructor");
    }
}

#[test]
fn implicit_constructor_survives_a_return_type_reference() {
    let found = created(&[(
        "Example.java",
        "\nclass Host { static class Base {} }\nclass Example {\n    Host.Base create() {\n        new Host.Base();\n        return new Host.Base();\n    }\n}\n",
    )]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0["metadata"]["type_path"], "Host.Base");
    assert_eq!(found[0].1["source_location"], "L5");
}

#[test]
fn ambiguous_owner_stays_unresolved() {
    let host = "package pkg; class Host { static class Base { Base() {} } }";
    let found = created(&[
        ("First.java", host),
        ("Second.java", host),
        (
            "Example.java",
            "class Example { Object create() { return new pkg.Host.Base(); } }",
        ),
    ]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn unchanged_caller_follows_a_constructor_added_or_removed() {
    let with = "class Host { static class Base { Base() {} } }";
    let without = "class Host { static class Base {  } }";
    let (_, edges) = matches_full_build(
        &[
            (
                "Example.java",
                "class Example { Object create() { return new Host.Base(); } }",
            ),
            ("Host.java", with),
        ],
        &[
            &[("Host.java", Some(without))],
            &[("Host.java", Some(with))],
        ],
    );
    assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 1);
}

#[test]
fn an_edited_caller_resolves_against_unchanged_types() {
    let main = "public class Main {\n    public void valid() { pkg.Status.OK.log(); }\n    Object make() { return new pkg.Host.Base(); }\n}\n";
    let edited = format!("{main}// edited\n");
    let (_, edges) = matches_full_build(
        &[
            (
                "pkg/Status.java",
                "package pkg;\npublic enum Status {\n    OK, ERR;\n    public void log() {}\n}\n",
            ),
            (
                "pkg/Host.java",
                "package pkg; public class Host { public static class Base { public Base() {} } }",
            ),
            ("Main.java", main),
        ],
        &[&[("Main.java", Some(&edited))]],
    );
    assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 2);
}
