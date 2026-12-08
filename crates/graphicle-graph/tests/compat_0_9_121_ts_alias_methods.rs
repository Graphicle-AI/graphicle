// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_ts_object_alias_methods.py
//! Direct method signatures on named structural TypeScript aliases
//! (Graphify 0.9.121: f3382739, 23a70ac0). They are reached only through a
//! typed receiver, and an unqualified `Readonly<{...}>` unwraps unless a
//! local binding named `Readonly` is in scope.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extract_languages::extract_language;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// `_method_edges`: `(owner label, method label, method line)` of every
/// `method` edge in one file.
fn method_edges(path: &Path, source: &str) -> BTreeSet<(String, String, String)> {
    fs::write(path, source).unwrap();
    let result = extract_language(path, "JS");
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut methods = BTreeSet::new();
    for e in result["edges"].as_array().unwrap() {
        if e["relation"] != "method" {
            continue;
        }
        let owner = &nodes[e["source"].as_str().unwrap()];
        let method = &nodes[e["target"].as_str().unwrap()];
        assert_eq!(Path::new(method["source_file"].as_str().unwrap()), path);
        assert_eq!(e["source_location"], method["source_location"]);
        methods.insert((
            owner["label"].as_str().unwrap().to_string(),
            method["label"].as_str().unwrap().to_string(),
            method["source_location"].as_str().unwrap().to_string(),
        ));
    }
    methods
}

fn set(items: &[(&str, &str, &str)]) -> BTreeSet<(String, String, String)> {
    items
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

#[test]
fn object_type_aliases_keep_direct_method_signatures() {
    for suffix in [".ts", ".tsx"] {
        let (_dir, root) = tmp();
        let methods = method_edges(
            &root.join(format!("ports{suffix}")),
            "interface InterfacePort { read(): number }\ntype AliasPort = {\n  read(): number;\n  inner: { nested(): number };\n};\ntype ReadonlyPort = Readonly</* member contract */ {\n  read(): number;\n}>;\n",
        );
        assert_eq!(
            methods,
            set(&[
                ("InterfacePort", ".read()", "L1"),
                ("AliasPort", ".read()", "L3"),
                ("ReadonlyPort", ".read()", "L7"),
            ]),
            "{suffix}"
        );
    }
}

#[test]
fn unrelated_generic_and_nested_members_are_not_alias_methods() {
    let (_dir, root) = tmp();
    let path = root.join("ports.ts");
    fs::write(
        &path,
        "type Box<T> = { inner: T };\ntype BoxedPort = Box<{ boxed(): number }>;\ntype QualifiedPort = Custom.Readonly<{ qualified(): number }>;\ntype NestedPort = { inner: Readonly<{ nested(): number }> };\n",
    )
    .unwrap();
    let result = extract_language(&path, "JS");
    assert!(
        !result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["relation"] == "method")
    );
    assert!(
        !result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"].as_str().unwrap().ends_with("()"))
    );
}

#[test]
fn shadowed_readonly_does_not_expose_methods_of_its_type_argument() {
    for declaration in [
        "type Readonly<T> = { inner: T };",
        "import type { Wrapper as Readonly } from './wrapper';",
    ] {
        let (_dir, root) = tmp();
        let methods = method_edges(
            &root.join("ports.ts"),
            &format!(
                "{declaration}\ntype WrappedPort = Readonly<{{ wrapped(): number }}>;\ntype DirectPort = {{ direct(): number }};\n"
            ),
        );
        assert_eq!(
            methods,
            set(&[("DirectPort", ".direct()", "L3")]),
            "{declaration}"
        );
    }
}

#[test]
fn unrelated_generic_parameter_does_not_hide_readonly_alias() {
    let (_dir, root) = tmp();
    let methods = method_edges(
        &root.join("ports.ts"),
        "function identity<Readonly>(item: Readonly): Readonly { return item; }\ntype WrappedPort = Readonly<{ read(): number }>;\ntype GenericPort<Readonly> = Readonly<{ hidden(): number }>;\n",
    );
    assert_eq!(methods, set(&[("WrappedPort", ".read()", "L2")]));
}

#[test]
fn readonly_declaration_only_shadows_its_lexical_scope() {
    let (_dir, root) = tmp();
    let methods = method_edges(
        &root.join("ports.ts"),
        "namespace Local {\n  type Shadowed = Readonly<{ hidden(): number }>;\n  type Readonly<T> = { inner: T };\n}\nnamespace Local { type Reopened = Readonly<{ write(): number }>; }\nnamespace Other { type Visible = Readonly<{ read(): number }>; }\ntype Outside = Readonly<{ open(): number }>;\n",
    );
    assert_eq!(
        methods,
        set(&[
            ("Reopened", ".write()", "L5"),
            ("Visible", ".read()", "L6"),
            ("Outside", ".open()", "L7"),
        ])
    );
}

#[test]
fn exported_readonly_shadows_across_reopened_namespaces() {
    for (first, second) in [
        (
            "namespace API./* nested */Ports { export type Wrapped = Readonly<{ hidden(): number }>; }",
            "namespace API { export type Readonly<T> = { inner: T }; }",
        ),
        (
            "namespace API { export type Wrapped = Readonly<{ hidden(): number }>; }",
            "namespace API { export declare class Readonly<T> { inner: T; } }",
        ),
        (
            "declare namespace API { namespace Ports { type Wrapped = Readonly<{ hidden(): number }>; } }",
            "declare namespace API { namespace Ports { type Readonly<T> = { inner: T }; } }",
        ),
    ] {
        let (_dir, root) = tmp();
        let methods = method_edges(
            &root.join("ports.ts"),
            &format!("{first}\n{second}\ntype Outside = Readonly<{{ open(): number }}>;\n"),
        );
        assert_eq!(methods, set(&[("Outside", ".open()", "L3")]), "{first}");
    }
}

#[test]
fn ambient_import_only_shadows_its_own_module_body() {
    let (_dir, root) = tmp();
    let methods = method_edges(
        &root.join("ports.ts"),
        "declare module 'base' { type Readonly<T> = { inner: T }; }\ndeclare module 'pkg' { import type { Readonly } from 'base';\n  type Hidden = Readonly<{ hidden(): number }>; }\ndeclare module 'pkg' { type Visible = Readonly<{ open(): number }>; }\n",
    );
    assert_eq!(methods, set(&[("Visible", ".open()", "L4")]));
}

fn extract_at(paths: &[PathBuf], root: &Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("cache")),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn alias_method_calls_require_a_typed_receiver() {
    let (_dir, root) = tmp();
    let ports = root.join("ports.ts");
    fs::write(
        &ports,
        "function identity<Readonly>(item: Readonly): Readonly { return item; }\nfunction read(): number { return 0; }\nexport type AliasPort = { read(): number };\ntype ReadonlyPort = Readonly<{ read(): number }>;\ntype OtherPort = { onlyOnPort(): number };\nfunction useBare() { return read(); }\nfunction useAlias(port: AliasPort) { return port.read(); }\nfunction useReadonly(wrapped: ReadonlyPort) { return wrapped.read(); }\nfunction useStatic() { return AliasPort.read(); }\nfunction useUnknown(x: unknown) { return x.read(); }\n",
    )
    .unwrap();
    let caller = root.join("caller.ts");
    fs::write(
        &caller,
        "import type { AliasPort } from './ports';\nfunction useImported(imported: AliasPort) { return imported.read(); }\nfunction useUnresolved() { return onlyOnPort(); }\n",
    )
    .unwrap();
    let result = extract_at(&[ports, caller], &root);
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["label"].as_str().unwrap().to_string(),
                n["id"].as_str().unwrap().to_string(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let edges = result["edges"].as_array().unwrap();
    let methods = edges
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let checked = [
        "useBare()",
        "useAlias()",
        "useReadonly()",
        "useImported()",
        "useStatic()",
        "useUnknown()",
        "useUnresolved()",
    ]
    .iter()
    .map(|name| nodes[*name].clone())
    .collect::<BTreeSet<_>>();
    let calls = edges
        .iter()
        .filter(|e| e["relation"] == "calls" && checked.contains(e["source"].as_str().unwrap()))
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect::<BTreeSet<_>>();
    let alias_method = methods[&nodes["AliasPort"]].clone();
    let expected = BTreeSet::from([
        (nodes["useBare()"].clone(), nodes["read()"].clone()),
        (nodes["useAlias()"].clone(), alias_method.clone()),
        (
            nodes["useReadonly()"].clone(),
            methods[&nodes["ReadonlyPort"]].clone(),
        ),
        (nodes["useImported()"].clone(), alias_method),
    ]);
    assert_eq!(calls, expected);
}

#[test]
fn alias_methods_do_not_supply_a_base_class() {
    for include_base in [false, true] {
        let (_dir, root) = tmp();
        let base_declaration = if include_base {
            "class Base {}\n".to_string()
        } else {
            // The declaration exists in TypeScript but is outside the
            // extraction.
            fs::write(root.join("base.d.ts"), "declare class Base {}\n").unwrap();
            "/// <reference path=\"./base.d.ts\" />\n".to_string()
        };
        let ports = root.join("ports.ts");
        fs::write(
            &ports,
            format!(
                "{base_declaration}export type AliasPort = {{ Base(): number }};\nclass Derived extends Base {{}}\n"
            ),
        )
        .unwrap();
        let result = extract_at(&[ports], &root);
        let labels = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["id"].as_str().unwrap().to_string(),
                    n["label"].as_str().unwrap().to_string(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert!(labels.values().any(|l| l == ".Base()"));
        let bases = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["relation"] == "inherits"
                    && labels
                        .get(e["source"].as_str().unwrap())
                        .map(String::as_str)
                        == Some("Derived")
            })
            .filter_map(|e| labels.get(e["target"].as_str().unwrap()).cloned())
            .collect::<BTreeSet<_>>();
        let expected = if include_base {
            BTreeSet::from(["Base".to_string()])
        } else {
            BTreeSet::new()
        };
        assert_eq!(bases, expected, "include_base={include_base}");
    }
}
