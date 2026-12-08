// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_inherited_member_resolution.py,
// tests/test_cpp_incremental_type_resolution.py
//! Inherited receiver members resolve only through unambiguous static base
//! paths (Graphify 0.9.106, 6edd017f).
mod cpp_support;
use cpp_support::*;
use graphicle::cpp_resolution::{CppTypeLookup, Owner};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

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
    files.extend(extra.iter().copied());
    c.run(&files)
}

fn none() -> BTreeSet<Call> {
    BTreeSet::new()
}

fn one(source: &str) -> BTreeSet<Call> {
    let c = Corpus::new();
    calls(&ex(&c, source, "", &[]).1, "Run()")
}

#[test]
fn inherited_methods_and_fields() {
    for expression in ["x.Work()", "x.actions.Work()"] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!("void Run(app::Derived& x) {{ {expression}; }}"),
            "\nnamespace app {\nstruct Actions { void Work(); };\nstruct Base { Actions actions; void Work(); };\nstruct Mid : Base {};\nstruct Derived : Mid {};\n}\n",
            &[],
        );
        let owner = if expression.contains("actions") {
            "app::Actions"
        } else {
            "app::Base"
        };
        assert_eq!(
            calls(&result, "Run()"),
            set(&[call(owner, ".Work()", "INFERRED")]),
            "{expression}"
        );
    }
}

#[test]
fn inherited_this_and_implicit_fields() {
    for expression in ["this->actions.Work()", "actions.Work()", "this->Work()"] {
        let c = Corpus::new();
        let (_, result) = ex(
            &c,
            &format!(
                "\nstruct Actions {{ void Work(); }};\nstruct Base {{ Actions actions; void Work(); }};\nstruct Derived : Base {{ void Run() {{ {expression}; }} }};\n"
            ),
            "",
            &[],
        );
        let (owner, confidence) = if expression.contains("actions") {
            ("Actions", "INFERRED")
        } else {
            ("Base", "EXTRACTED")
        };
        assert_eq!(
            calls(&result, ".Run()"),
            set(&[call(owner, ".Work()", confidence)]),
            "{expression}"
        );
    }
}

#[test]
fn nearest_member_hides_a_base_member() {
    assert_eq!(
        one(
            "\nstruct First { void Work(); }; struct Second { void Work(); };\nstruct Base { First actions; void Work(); };\nstruct Derived : Base { Second actions; void Work(); };\nvoid Run(Derived& x) { x.actions.Work(); x.Work(); }\n"
        ),
        set(&[
            call("Second", ".Work()", "INFERRED"),
            call("Derived", ".Work()", "INFERRED")
        ])
    );
}

#[test]
fn a_derived_declaration_blocks_a_base_method() {
    for hidden in [
        "int Work;",
        "using Work = int;",
        "struct Work {};",
        "enum { Work };",
        "union Work { int x; };",
        "union { int Work; };",
        "void Work(int); void Work(double);",
    ] {
        let found = one(&format!(
            "\nstruct Base {{ void Work(); }};\nstruct Derived : Base {{ {hidden} }};\nvoid Run(Derived& x) {{ x.Work(); }}\n"
        ));
        assert!(
            !found
                .iter()
                .any(|(owner, _, _)| owner.as_deref() == Some("Base")),
            "{hidden}"
        );
    }
}

#[test]
fn a_hidden_this_member_is_not_rebound_to_a_base_method() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "\nstruct Base { void Work(); };\nstruct Derived : Base { using Work = int; void Run() { this->Work(); } };\n",
        "",
        &[],
    );
    assert_eq!(calls(&result, ".Run()"), none());
}

#[test]
fn unknown_derived_field_hides_the_base_field() {
    assert_eq!(
        one(
            "\nstruct Actions { void Work(); }; struct Base { Actions actions; };\nstruct Derived : Base { Missing actions; };\nvoid Run(Derived& x) { x.actions.Work(); }\n"
        ),
        none()
    );
}

#[test]
fn multiple_or_unknown_base_candidates_are_not_guessed() {
    for bases in ["Left, Right", "Left, Missing", "Missing, Left"] {
        assert_eq!(
            one(&format!(
                "\nstruct Left {{ void Work(); }}; struct Right {{ void Work(); }};\nstruct Derived : {bases} {{}};\nvoid Run(Derived& x) {{ x.Work(); }}\n"
            )),
            none(),
            "{bases}"
        );
    }
}

#[test]
fn multiple_inheritance_with_one_member_candidate_is_supported() {
    assert_eq!(
        one(
            "\nstruct Left { void Work(); }; struct Right { void Other(); };\nstruct Derived : Left, Right {};\nvoid Run(Derived& x) { x.Work(); }\n"
        ),
        set(&[call("Left", ".Work()", "INFERRED")])
    );
}

#[test]
fn nonvirtual_diamond_is_ambiguous_even_with_one_method_node() {
    assert_eq!(
        one(
            "\nstruct Base { void Work(); }; struct Left : Base {}; struct Right : Base {};\nstruct Derived : Left, Right {};\nvoid Run(Derived& x) { x.Work(); }\n"
        ),
        none()
    );
}

#[test]
fn unsupported_bases_are_not_guessed() {
    for base in ["Missing", "Unknown<Actions>", "virtual Actions"] {
        assert_eq!(
            one(&format!(
                "\nstruct Actions {{ void Work(); }}; struct Derived : {base} {{}};\nvoid Run(Derived& x) {{ x.Work(); }}\n"
            )),
            none(),
            "{base}"
        );
    }
}

#[test]
fn inheritance_cycle_stops() {
    assert_eq!(
        one(
            "\nstruct First; struct Second : First {}; struct First : Second {};\nvoid Run(First& x) { x.Work(); }\n"
        ),
        none()
    );
}

#[test]
fn inherited_overload_family_is_not_a_unique_target() {
    assert_eq!(
        one(
            "\nstruct Base { void Work(int); void Work(double); }; struct Derived : Base {};\nvoid Run(Derived& x) { x.Work(1); }\n"
        ),
        none()
    );
}

#[test]
fn virtual_call_stays_on_its_declared_static_base() {
    assert_eq!(
        one(
            "\nstruct Base { virtual void Work(); }; struct Derived : Base { void Work() override; };\nvoid Run(Base& x) { x.Work(); }\n"
        ),
        set(&[call("Base", ".Work()", "INFERRED")])
    );
}

#[test]
fn aliased_base_preserves_namespace_and_case() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(app::Derived& x) { x.Work(); x.work(); }",
        "namespace app { struct Base { void Work(); }; using Parent = Base; struct Derived : Parent {}; }",
        &[(
            "other.hpp",
            "namespace other { struct Base { void Work(); }; }",
        )],
    );
    assert_eq!(
        calls(&result, "Run()"),
        set(&[call("app::Base", ".Work()", "INFERRED")])
    );
}

#[test]
fn a_scope_qualified_inherited_static_call() {
    assert_eq!(
        one(
            "\nstruct Base { static void Work(); }; struct Derived : Base {};\nvoid Run() { Derived::Work(); }\n"
        ),
        set(&[call("Base", ".Work()", "EXTRACTED")])
    );
}

#[test]
fn a_scope_qualified_call_preserves_receiver_case() {
    assert_eq!(
        one(
            "\nstruct Base { static void Work(); }; struct Derived : Base {};\nvoid Run() { DERIVED::Work(); }\n"
        ),
        none()
    );
}

#[test]
fn an_inherited_field_uses_its_declaring_class_alias() {
    assert_eq!(
        one(
            "\nstruct Actions { void Work(); };\nstruct Base { using Alias = Actions; Alias actions; }; struct Derived : Base {};\nvoid Run(Derived& x) { x.actions.Work(); }\n"
        ),
        set(&[call("Actions", ".Work()", "INFERRED")])
    );
}

#[test]
fn unincluded_base_is_not_supplied_by_the_corpus() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "struct Derived : Base {}; void Run(Derived& x) { x.Work(); }",
        "",
        &[("other.hpp", "struct Base { void Work(); };")],
    );
    assert_eq!(calls(&result, "Run()"), none());
}

#[test]
fn deep_inheritance_stops_without_recursion_failure() {
    let mut types = vec!["struct Base0 { void Work(); };".to_string()];
    types.extend((1..128).map(|i| format!("struct Base{i} : Base{} {{}};", i - 1)));
    assert_eq!(
        one(&format!(
            "{}\nvoid Run(Base127& x) {{ x.Work(); }}",
            types.join("\n")
        )),
        none()
    );
}

#[test]
fn incremental_caller_reuses_persisted_base_and_field_facts() {
    let c = Corpus::new();
    let (paths, original) = ex(
        &c,
        "void Run(Derived& x) { x.actions.Work(); }",
        "\nstruct Actions { void Work(); }; struct Base { Actions actions; }; struct Derived : Base {};\n",
        &[],
    );
    let (nodes, edges) = context(&original, "use.cpp");
    let fresh = c.extract_with_context(&paths[..1], nodes, edges);
    assert_eq!(
        calls(&combine(&original, &fresh), "Run()"),
        set(&[call("Actions", ".Work()", "INFERRED")])
    );
}

#[test]
fn include_visibility_follows_include_positions() {
    let c = Corpus::new();
    let (_, result) = ex(
        &c,
        "void Run(Derived& x) { x.Work(); }",
        "#include \"base.hpp\"\nstruct Derived : Base {};",
        &[("base.hpp", "struct Base { void Work(); };")],
    );
    let lookup = CppTypeLookup::new(
        result["nodes"].as_array().unwrap(),
        result["edges"].as_array().unwrap(),
    );
    let all = ["use.cpp", "types.hpp", "base.hpp"]
        .map(str::to_string)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let set_of =
        |v: std::rc::Rc<rustc_hash::FxHashSet<String>>| v.iter().cloned().collect::<BTreeSet<_>>();
    assert_eq!(set_of(lookup.reachable("use.cpp", 100)), all);
    assert_eq!(set_of(lookup.reachable("use.cpp", 200)), all);
    assert_eq!(
        set_of(lookup.reachable("use.cpp", 0)),
        BTreeSet::from(["use.cpp".to_string()])
    );
}

#[test]
fn absent_members_are_absent_through_shared_inheritance_subtrees() {
    let mut source = vec!["struct A0 {}; struct B0 {};".to_string()];
    source.extend((1..13).map(|i| {
        format!(
            "struct A{i} : A{p}, B{p} {{}}; struct B{i} : A{p}, B{p} {{}};",
            p = i - 1
        )
    }));
    let c = Corpus::new();
    let (_, result) = ex(&c, &source.join("\n"), "", &[]);
    let lookup = CppTypeLookup::new(
        result["nodes"].as_array().unwrap(),
        result["edges"].as_array().unwrap(),
    );
    let owner = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["_cpp_qualified"] == "A12")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lookup.member_owner(&owner, "Missing", "method"),
        Owner::Absent
    );
}
