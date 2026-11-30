// Adapted from Graphify 0.9.113, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_languages.py, tests/test_ruby_mixins.py,
// tests/test_python_inherited_method_calls.py, tests/test_rust_traits.py
//! Extraction changes ported from Graphify 0.9.113: calls under Swift and
//! Kotlin operators, Ruby `private def`, Ruby `class << self` mixins,
//! parameterized Python bases and Rust prelude-trait arguments.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

/// `(source label, target label)` of every `relation` edge.
fn pairs(r: &Value, relation: &str) -> BTreeSet<(String, String)> {
    let nodes = r["nodes"].as_array().unwrap();
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .unwrap_or_else(|| id.as_str().unwrap_or(""))
            .to_string()
    };
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect()
}

fn has(set: &BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    set.contains(&(a.to_string(), b.to_string()))
}

#[test]
fn swift_call_that_is_an_operator_operand_is_kept() {
    let r = run(&[(
        "Validator.swift",
        "final class Validator {\n    var base: Int { 1 }\n    func check() -> Bool { return !isEmpty() }\n    func total() -> Int { return base + bonus() }\n    func scaled() -> Int { return base * self.factor() }\n    func mixed() -> Int { return base + base * factor() }\n    func implicit() -> Other { return .make() }\n    func isEmpty() -> Bool { false }\n    func bonus() -> Int { 1 }\n    func factor() -> Int { 2 }\n    func make() -> Int { 3 }\n}\n",
    )]);
    let calls = pairs(&r, "calls");
    assert!(has(&calls, ".check()", ".isEmpty()"), "{calls:?}");
    assert!(has(&calls, ".total()", ".bonus()"), "{calls:?}");
    assert!(has(&calls, ".scaled()", ".factor()"), "{calls:?}");
    assert!(has(&calls, ".mixed()", ".factor()"), "{calls:?}");
    assert!(!has(&calls, ".implicit()", ".make()"), "{calls:?}");
}

#[test]
fn kotlin_call_under_prefix_operator_is_kept() {
    let r = run(&[(
        "Validator.kt",
        "class Validator {\n    fun check(): Boolean = !isEmpty()\n    fun negated(): Int = -bonus()\n    fun isEmpty(): Boolean {\n        return false\n    }\n    fun bonus(): Int {\n        return 1\n    }\n}\n",
    )]);
    let calls = pairs(&r, "calls");
    assert!(has(&calls, ".check()", ".isEmpty()"), "{calls:?}");
    assert!(has(&calls, ".negated()", ".bonus()"), "{calls:?}");
}

#[test]
fn ruby_def_passed_to_access_modifier_stays_a_method() {
    let r = run(&[(
        "billing.rb",
        "class Billing\n  def charge\n    validate\n  end\n\n  private def validate\n  end\n\n  private_class_method def self.audit\n  end\nend\n",
    )]);
    let labels = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["label"].as_str())
        .collect::<BTreeSet<_>>();
    assert!(labels.contains(".validate()") && !labels.contains("validate()"));
    assert!(labels.contains(".audit()") && !labels.contains("audit()"));
    let methods = pairs(&r, "method");
    assert!(has(&methods, "Billing", ".validate()"), "{methods:?}");
    assert!(has(&methods, "Billing", ".audit()"), "{methods:?}");
    assert!(has(&pairs(&r, "calls"), ".charge()", ".validate()"));
}

#[test]
fn ruby_include_in_singleton_class_emits_mixes_in() {
    let r = run(&[
        (
            "concern.rb",
            "module Announceable\n  def announce; end\nend\n",
        ),
        (
            "broadcaster.rb",
            "class Broadcaster\n  class << self\n    include Announceable\n  end\nend\n",
        ),
    ]);
    assert!(has(&pairs(&r, "mixes_in"), "Broadcaster", "Announceable"));
    let r = run(&[
        ("m.rb", "module M\n  def m; end\nend\n"),
        (
            "c.rb",
            "class C\n  obj = Object.new\n  class << obj\n    include M\n  end\nend\n",
        ),
    ]);
    assert!(!has(&pairs(&r, "mixes_in"), "C", "M"));
}

#[test]
fn python_parameterized_base_inherits_and_reaches_inherited_calls() {
    let r = run(&[
        (
            "base.py",
            "from typing import Generic, TypeVar\nT = TypeVar('T')\nclass Base(Generic[T]):\n    def m(self):\n        return 1\n",
        ),
        (
            "repo.py",
            "from base import Base\nclass Repo(Base[int]):\n    def run(self):\n        return self.m()\n",
        ),
    ]);
    assert!(has(&pairs(&r, "inherits"), "Repo", "Base"));
    assert!(has(&pairs(&r, "calls"), ".run()", ".m()"));
    // Generic arguments never become parents.
    assert!(!has(&pairs(&r, "inherits"), "Repo", "int"));
}

#[test]
fn rust_prelude_trait_argument_is_not_the_trait() {
    let r = run(&[(
        "lib.rs",
        "pub struct A;\npub struct B;\nimpl From<A> for B {\n    fn from(_: A) -> B { B }\n}\n",
    )]);
    assert!(!pairs(&r, "implements").iter().any(|(_, t)| t == "A"));
}

// --- `_name`/`name` twins keep their own nodes (Ruby, Lua, Scala, Elixir) --

/// The ids of the nodes labelled `label`.
fn ids(r: &Value, label: &str) -> Vec<String> {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == label)
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn twins_keep_their_own_nodes() {
    let cases: [(&str, &str, &str, &str); 4] = [
        (
            "attrs.rb",
            "class Attrs\n  def _read_attribute\n  end\n\n  def read_attribute\n    _read_attribute\n  end\nend\n",
            "._read_attribute()",
            ".read_attribute()",
        ),
        (
            "mod.lua",
            "local M = {}\nfunction M._load()\nend\nfunction M.load()\n  M._load()\nend\nreturn M\n",
            "M._load()",
            "M.load()",
        ),
        (
            "Box.scala",
            "class Box {\n  private var n = 0\n  def size: Int = n\n  def size_=(v: Int): Unit = { n = v }\n}\n",
            ".size_=()",
            ".size()",
        ),
        (
            "repo.ex",
            "defmodule Repo do\n  def get(id), do: id\n  def get!(id), do: get(id)\nend\n",
            "get!()",
            "get()",
        ),
    ];
    for (file, text, private, public) in cases {
        let r = run(&[(file, text)]);
        let (a, b) = (ids(&r, private), ids(&r, public));
        assert_eq!((a.len(), b.len()), (1, 1), "{file}: {:?}", r["nodes"]);
        assert_ne!(a[0], b[0], "{file}");
        // The public name keeps the plain id; the other is salted from it.
        assert!(
            a[0].starts_with(&format!("{}_", b[0])),
            "{file}: {a:?} {b:?}"
        );
    }
}

// --- tsconfig `extends` and exact `paths` reach scanned files (#5223) -----

fn run_tree(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(dir.path().join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

/// `(source file, relation, target file, target file_type)` of the edges
/// that are not `contains`, files root-relative.
fn file_edges(r: &Value) -> BTreeSet<(String, String, String, String)> {
    let nodes = r["nodes"].as_array().unwrap();
    let node = |id: &Value| nodes.iter().find(|n| n["id"] == *id);
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] != "contains")
        .filter_map(|e| {
            let (a, b) = (node(&e["source"])?, node(&e["target"])?);
            Some((
                a["source_file"].as_str()?.to_string(),
                e["relation"].as_str()?.to_string(),
                b["source_file"].as_str().unwrap_or("").to_string(),
                b["file_type"].as_str().unwrap_or("").to_string(),
            ))
        })
        .collect()
}

#[test]
fn tsconfig_local_extends_points_at_the_real_config() {
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str);
    let cases: [Case<'_>; 4] = [
        (
            &[
                ("a/tsconfig.json", "{}"),
                ("a/tsconfig.build.json", "{\"extends\":\"./tsconfig.json\"}"),
            ],
            "a/tsconfig.build.json",
            "a/tsconfig.json",
        ),
        (
            &[
                ("base.json", "{\"compilerOptions\":{\"strict\":true}}"),
                ("tsconfig.json", "{\"extends\":[\"./base.json\"]}"),
            ],
            "tsconfig.json",
            "base.json",
        ),
        (
            &[
                (
                    "tsconfig.base.json",
                    "{\"compilerOptions\":{\"strict\":true}}",
                ),
                ("tsconfig.json", "{\"extends\":\"./tsconfig.base\"}"),
            ],
            "tsconfig.json",
            "tsconfig.base.json",
        ),
        (
            &[
                (
                    "tsconfig.base.json",
                    "{\"compilerOptions\":{\"strict\":true}}",
                ),
                (
                    "pkg/tsconfig.json",
                    "{\"extends\":\"../tsconfig.base.json\"}",
                ),
            ],
            "pkg/tsconfig.json",
            "tsconfig.base.json",
        ),
    ];
    for (files, citing, target) in cases {
        let edges = file_edges(&run_tree(files));
        assert!(
            edges.contains(&(
                citing.into(),
                "extends".into(),
                target.into(),
                "code".into()
            )),
            "{citing}: {edges:?}"
        );
    }
}

#[test]
fn tsconfig_exact_paths_alias_references_its_file() {
    for config in [
        "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@demo\":[\"src/index.ts\"]}}}",
        "{\"compilerOptions\":{\"paths\":{\"@demo\":[\"./src/index.ts\"]}}}",
        "{\"compilerOptions\":{\"baseUrl\":\"./src\",\"paths\":{\"@demo\":[\"index.ts\"]}}}",
        "{\"compilerOptions\":{\"paths\":{\"@demo\":[\"gone.ts\",\"src/index.ts\"]}}}",
        "{\"compilerOptions\":{\"paths\":{\"@demo\":[\"src/index\"]}}}",
    ] {
        let edges = file_edges(&run_tree(&[
            ("tsconfig.json", config),
            ("src/index.ts", "export const a = 1;"),
        ]));
        assert!(
            edges.contains(&(
                "tsconfig.json".into(),
                "references".into(),
                "src/index.ts".into(),
                "code".into()
            )),
            "{config}: {edges:?}"
        );
    }
    for config in [
        "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*\"]}}}",
        "{\"compilerOptions\":{\"paths\":{\"@demo\":[\"gone.ts\"]}}}",
    ] {
        let edges = file_edges(&run_tree(&[
            ("tsconfig.json", config),
            ("src/index.ts", "export const a = 1;"),
        ]));
        assert!(
            !edges.iter().any(|e| e.1 == "references"),
            "{config}: {edges:?}"
        );
    }
}

/// Graphify 0.9.112 (#5264): a Pascal unit whose string starts with an
/// escaped apostrophe, or with a directive between a routine header and its
/// `begin`, keeps the declarations after it.
#[test]
fn pascal_units_the_grammar_cannot_parse_are_recovered() {
    for (file, text, later) in [
        (
            "SqlBuilder.pas",
            "unit SqlBuilder;\n\ninterface\n\ntype\n  TSqlBuilder = class\n    function QuotedLookup(const Name: string): string;\n    function AfterTheQuotedLiteral: Integer;\n  end;\n\nimplementation\n\nfunction TSqlBuilder.QuotedLookup(const Name: string): string;\nbegin\n  Result := 'select db_id('''+Name+''') as dbname';\nend;\n\nfunction TSqlBuilder.AfterTheQuotedLiteral: Integer;\nbegin\n  Result := 1;\nend;\n\nend.\n",
            "AfterTheQuotedLiteral",
        ),
        (
            "Guarded.pas",
            "unit Guarded;\n\ninterface\n\ntype\n  TGuarded = class\n    procedure WithGuardedLocals;\n    function AfterTheDirective: Integer;\n  end;\n\nimplementation\n\nprocedure TGuarded.WithGuardedLocals;\n{$IFDEF SOME_BUILD}\nvar\n  Scratch: Integer;\n{$ENDIF}\nbegin\n{$IFDEF SOME_BUILD}\n  Scratch := 1;\n{$ENDIF}\nend;\n\nfunction TGuarded.AfterTheDirective: Integer;\nbegin\n  Result := 2;\nend;\n\nend.\n",
            "AfterTheDirective",
        ),
    ] {
        let r = run(&[(file, text)]);
        let found = r["nodes"].as_array().unwrap().iter().any(|n| {
            n["label"].as_str().is_some_and(|l| l.contains(later))
                && n["source_location"] != "L8"
                && n["source_location"] != "L7"
        });
        assert!(found, "{file}: {:?}", r["nodes"]);
    }
}
