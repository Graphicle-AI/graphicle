// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_alias_member_resolution.py
//! Alias receiver calls use lexical declarations and explicit include
//! reachability (Graphify 0.9.106, 988389ce, f724030c, 0f62e663).
mod cpp_support;
use cpp_support::*;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// `_extract`: `use.cpp` (including `types.hpp` when a header is given),
/// then the header, then the extra files.
fn ex(c: &Corpus, source: &str, header: &str, extra: &[(&str, &str)]) -> (Vec<PathBuf>, Value) {
    let use_text = if header.is_empty() {
        source.to_string()
    } else {
        format!("#include \"types.hpp\"\n{source}")
    };
    let mut files: Vec<(&str, &str)> = vec![("use.cpp", use_text.as_str())];
    if !header.is_empty() {
        files.push(("types.hpp", header));
    }
    for &(name, text) in extra {
        match files.iter_mut().find(|entry| entry.0 == name) {
            Some(entry) => entry.1 = text,
            None => files.push((name, text)),
        }
    }
    c.run(&files)
}

fn none() -> BTreeSet<Call> {
    BTreeSet::new()
}

#[test]
fn namespace_alias_receiver() {
    for (declaration, type_name, expression) in [
        ("using Alias = Worker;", "Alias&", "x.Work()"),
        ("typedef Worker Alias;", "Alias&", "x.Work()"),
        ("using Alias = Worker*;", "Alias", "x->Work()"),
        ("typedef Worker* Alias;", "Alias", "x->Work()"),
        (
            "using First = Worker; using Alias = First;",
            "Alias&",
            "x.Work()",
        ),
        (
            "using Alias = std::unique_ptr<Worker>;",
            "Alias&",
            "x->Work()",
        ),
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!("void Run(app::{type_name} x) {{ {expression}; }}"),
            &format!("namespace app {{ struct Worker {{ void Work(); }}; {declaration} }}"),
            &[],
        );
        assert_eq!(
            calls(&result, "Run()"),
            set(&[call("app::Worker", ".Work()", "INFERRED")]),
            "{declaration}"
        );
    }
}

#[test]
fn local_aliases_use_the_receiver_declaration_scope() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        r#"
struct First { void Work(); }; struct Second { void Work(); };
using Alias = First;
void Run() {
    Alias outer;
    { using Alias = Second; Alias inner; inner.Work(); }
    { outer.Work(); using Alias = Second; }
}
"#,
        "",
        &[],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[
            call("First", ".Work()", "INFERRED"),
            call("Second", ".Work()", "INFERRED")
        ])
    );
}

/// Every node and edge as sorted canonical JSON.
fn canonical(result: &Value, key: &str) -> Vec<String> {
    let mut items = result[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>();
    items.sort();
    items
}

#[test]
fn line_endings_preserve_lookup_facts_and_resolution() {
    let types = r#"// café: UTF-8 bytes before every stored position
struct Worker { void Work(); };
struct Other { void Work(); };
using Alias = Worker;
struct Base { Alias item; };
struct Derived : Base {};
"#;
    let uses = r#"// café: includes must not become retroactive
void Before(Alias& x) { x.Work(); }
#include "types.hpp"
void Run(Derived& x) { x.item.Work(); }
void Local() {
    Alias outer;
    { using Alias = Other; Alias inner; inner.Work(); }
    outer.Work();
}
void Hidden() { using Alias = Missing; Alias x; x.Work(); }
"#;
    for mixed in [false, true] {
        for final_newline in [false, true] {
            let c = Corpus::new();
            let files = [("types.hpp", types), ("use.cpp", uses)].map(|(name, text)| {
                let text = if final_newline {
                    text.to_string()
                } else {
                    text.trim_end_matches('\n').to_string()
                };
                (name, text)
            });
            let paths = files
                .iter()
                .map(|(name, text)| c.write(name, text))
                .collect::<Vec<_>>();
            let expected = c.extract(&paths);
            assert_eq!(
                calls(&expected, "Run()"),
                set(&[call("Worker", ".Work()", "INFERRED")])
            );
            assert_eq!(
                calls(&expected, "Local()"),
                set(&[
                    call("Worker", ".Work()", "INFERRED"),
                    call("Other", ".Work()", "INFERRED")
                ])
            );
            assert_eq!(calls(&expected, "Before()"), none());
            assert_eq!(calls(&expected, "Hidden()"), none());
            let crlf = |text: &str| {
                if mixed {
                    text.replacen('\n', "\r\n", 2)
                } else {
                    text.replace('\n', "\r\n")
                }
            };
            for (path, (_, text)) in paths.iter().zip(&files) {
                fs::write(path, crlf(text)).unwrap();
            }
            // Re-extraction, then the warm AST-cache path.
            for _ in 0..2 {
                let actual = c.extract(&paths);
                for key in ["nodes", "edges"] {
                    assert_eq!(
                        canonical(&actual, key),
                        canonical(&expected, key),
                        "mixed={mixed} final_newline={final_newline} {key}"
                    );
                }
            }
            for (path, (_, text)) in paths.iter().zip(&files) {
                assert_eq!(fs::read(path).unwrap(), crlf(text).into_bytes());
            }
        }
    }
}

#[test]
fn class_alias_types_a_field() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { void Work(); };\nstruct Owner { using Alias = Worker; Alias item; void Run() { item.Work(); } };\n",
        "",
        &[],
    );
    assert_eq!(
        calls(&result, ".Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn scope_qualified_alias_call() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { static void Work(); }; using Alias = Worker;\nvoid Run() { Alias::Work(); }\n",
        "",
        &[],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "EXTRACTED")])
    );
}

#[test]
fn alias_target_cannot_be_supplied_by_an_unincluded_header() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "using Alias = Worker; void Run(Alias& x) { x.Work(); }",
        "",
        &[("other.hpp", "struct Worker { void Work(); };")],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn include_after_a_receiver_declaration_is_not_retroactive() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(Alias& x) { x.Work(); }\n#include \"other.hpp\"",
        "",
        &[(
            "other.hpp",
            "struct Worker { void Work(); }; using Alias = Worker;",
        )],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn transitive_include_alias() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(Alias& x) { x.Work(); }",
        "#include \"other.hpp\"",
        &[(
            "other.hpp",
            "struct Worker { void Work(); }; using Alias = Worker;",
        )],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn unknown_or_unsupported_alias_does_not_guess() {
    for declaration in [
        "using Alias = Missing;",
        "using Alias = Alias;",
        "using Alias = Other; using Other = Alias;",
        "using Alias = std::vector<Worker>;",
        "template<class T> using Alias = T;",
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!(
                "\nstruct Worker {{ void Work(); }}; {declaration}\nvoid Run(Alias& x) {{ x.Work(); }}\n"
            ),
            "",
            &[],
        );
        assert_eq!(calls(&result, "Run()"), none(), "{declaration}");
    }
}

#[test]
fn later_alias_and_wrong_case_are_not_visible() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { void Work(); }; using alias = Worker;\nvoid Run(Alias& x) { x.Work(); }\nusing Alias = Worker;\n",
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn unincluded_alias_and_target_are_not_visible() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(Alias& x) { x.Work(); }",
        "",
        &[(
            "other.hpp",
            "struct Worker { void Work(); }; using Alias = Worker;",
        )],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn unknown_local_alias_hides_an_outer_alias() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { void Work(); }; using Alias = Worker;\nvoid Run() { using Alias = Missing; Alias x; x.Work(); }\n",
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn namespace_directives_do_not_choose_between_ambiguous_aliases() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        r#"
namespace a { struct Worker { void Work(); }; using Alias = Worker; }
namespace b { struct Worker { void Work(); }; using Alias = Worker; }
using namespace a; using namespace b;
void Run(Alias& x) { x.Work(); }
"#,
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn a_named_struct_typedef_is_still_a_receiver_type() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\ntypedef struct Worker { void Work(); } Worker;\nvoid Run(Worker& x) { x.Work(); }\n",
        "",
        &[],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn unimported_namespace_type_is_not_visible_by_simple_name() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nnamespace app { struct Worker { void Work(); }; }\nvoid Run(Worker& x) { x.Work(); }\n",
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn deep_alias_chains_stop_without_recursion_failure() {
    let mut aliases = vec!["using Alias0 = Worker;".to_string()];
    aliases.extend((1..128).map(|i| format!("using Alias{i} = Alias{};", i - 1)));
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        &format!(
            "struct Worker {{ void Work(); }};\n{}\nvoid Run(Alias127& x) {{ x.Work(); }}",
            aliases.join("\n")
        ),
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn conditional_alias_alternatives_are_not_configured() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        r#"
struct First { void Work(); }; struct Second { void Work(); };
#if PICK_FIRST
using Alias = First;
#else
using Alias = Second;
#endif
void Run(Alias& x) { x.Work(); }
"#,
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn a_conditional_alias_hides_an_outer_alias_without_becoming_configured() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        r#"
struct First { void Work(); }; struct Second { void Work(); }; using Alias = First;
void Run() {
#ifdef PICK_SECOND
using Alias = Second;
#endif
Alias x; x.Work();
}
"#,
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn a_conventional_header_guard_allows_an_alias() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(Alias& x) { x.Work(); }",
        "\n#ifndef TYPES_HPP\n#define TYPES_HPP\nstruct Worker { void Work(); }; using Alias = Worker;\n#endif\n",
        &[],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn a_later_class_alias_blocks_an_outer_alias_in_an_inline_body() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Good { void Work(); }; struct Bad { void Work(); }; using Alias = Good;\nstruct Holder { void Run() { Alias x; x.Work(); } using Alias = Bad; };\n",
        "",
        &[],
    );
    assert!(
        !calls(&result, ".Run()")
            .iter()
            .any(|(owner, _, _)| owner.as_deref() == Some("Good"))
    );
}

#[test]
fn a_qualified_prefix_blocks_fallback_to_an_outer_namespace() {
    for shadow in [
        "namespace Good = Other;",
        "using Good = Other;",
        "namespace Good {}",
        "struct Good {};",
        "union Good {};",
    ] {
        let other = if shadow.starts_with("namespace Good =") {
            "namespace Other {}"
        } else {
            "struct Other {};"
        };
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!(
                "\nnamespace Good {{ struct Type {{ void Work(); }}; }}\n{other}\nnamespace app {{ {shadow} void Run(Good::Type& x) {{ x.Work(); }} }}\n"
            ),
            "",
            &[],
        );
        assert_eq!(calls(&result, "Run()"), none(), "{shadow}");
    }
}

#[test]
fn incremental_alias_receiver_uses_persisted_header_facts() {
    let c = Corpus::new();
    let (paths, original) = ex(
        &c,
        "void Run(app::Alias& x) { x.Work(); }",
        "namespace app { struct Worker { void Work(); }; using Alias = Worker; }",
        &[],
    );
    let (nodes, edges) = context(&original, "use.cpp");
    let fresh = c.extract_with_context(&paths[..1], nodes, edges);
    assert_eq!(
        calls(&combine(&original, &fresh), "Run()"),
        set(&[call("app::Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn an_unknown_alias_does_not_park_an_unrelated_class_name() {
    for source in [
        "using Alias = Foreign; void Run(Alias& x) { x.Work(); }",
        "void Run() { using Alias = Foreign; Alias x; x.Work(); }",
        "void Run() { using Alias = Foreign; Alias::Work(); }",
    ] {
        let c = Corpus::new();
        let (_, result) = ex(&c, source, "", &[]);
        let parked = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|n| {
                n["metadata"]["unresolved_calls"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .any(|entry| entry["receiver_type"] == "Alias");
        assert!(!parked, "{source}");
    }
}

#[test]
fn root_relative_literal_include_keeps_the_existing_import_proof() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "",
        "",
        &[
            (
                "Client/Runner.cpp",
                "#include \"Engine/Worker.hpp\"\nvoid Run(Alias& x) { x.Work(); }",
            ),
            (
                "Engine/Worker.hpp",
                "struct Worker { void Work(); }; using Alias = Worker;",
            ),
        ],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn feature_blocks_and_partial_guards_do_not_configure_aliases() {
    for header in [
        "struct Worker { void Work(); };\n#ifndef FEATURE\n#define FEATURE\nusing Alias = Worker;\n#endif",
        "#ifndef TYPES_HPP\n#define TYPES_HPP\nstruct Worker { void Work(); }; using Alias = Worker;\n#else\nint version;\n#endif",
        "struct Worker { void Work(); };\n#ifdef FEATURE\nusing Alias = Worker;\n#endif",
    ] {
        let c = Corpus::new();
        let (_, result) = ex(&c, "void Run(Alias& x) { x.Work(); }", header, &[]);
        assert_eq!(calls(&result, "Run()"), none(), "{header}");
    }
}

#[test]
fn anonymous_nested_namespace_alias_does_not_become_a_global_alias() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { void Work(); };\nnamespace app { namespace { using Alias = Worker; } }\nvoid Run(Alias& x) { x.Work(); }\n",
        "",
        &[],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn smart_pointer_pointees_do_not_erase_reference_aliases() {
    for target in [
        "std::unique_ptr<Worker&>",
        "std::shared_ptr<Worker&&>",
        "std::unique_ptr<Ref>",
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!(
                "\nstruct Worker {{ void Work(); }}; using Ref = Worker&; using Alias = {target};\nvoid Run(Alias& x) {{ x->Work(); }}\n"
            ),
            "",
            &[],
        );
        assert_eq!(calls(&result, "Run()"), none(), "{target}");
    }
}

#[test]
fn reference_aliases_still_type_an_ordinary_receiver() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Worker { void Work(); }; using Alias = Worker&;\nvoid Run(Alias x) { x.Work(); }\n",
        "",
        &[],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("Worker", ".Work()", "INFERRED")])
    );
}

#[test]
fn a_shadowed_std_namespace_is_not_a_standard_pointer_wrapper() {
    for (prefix, expected) in [
        ("std", none()),
        ("::std", set(&[call("Wrong", ".Work()", "INFERRED")])),
    ] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!(
                "\nstruct Wrong {{ void Work(); }}; struct Actual {{ void Work(); }};\nnamespace app {{\nnamespace std {{ template<class T> struct unique_ptr {{ Actual* operator->(); }}; }}\nusing Alias = {prefix}::unique_ptr<Wrong>;\nvoid Run(Alias& x) {{ x->Work(); }}\n}}\n"
            ),
            "",
            &[],
        );
        assert_eq!(calls(&result, "Run()"), expected, "{prefix}");
    }
}
