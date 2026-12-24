// Adapted from Graphify 0.9.133 (9064f64a, #6262), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_csharp_initializer_calls.py
//! C#: a call in a field, property or event initializer belongs to the type,
//! typed by the type's fields and by the initializer's own lambda scopes.
mod compat133;
use compat133::*;
use serde_json::Value;
use std::collections::BTreeSet;

const HELPER: &str = "namespace App;\npublic class Helper {\n  public Helper() { }\n  public Helper(int n) { }\n  public int Run() { return 1; }\n  public static Helper Make() { return null; }\n  public static T Get<T>() { return default; }\n}\npublic class Other { public int Run() { return 2; } }\n";

fn extract_with(source: &str, others: &[(&str, &str)]) -> Value {
    let named = |code: &str| format!("namespace App;\n{code}");
    let mut files = vec![
        ("Helper.cs".to_string(), HELPER.to_string()),
        ("Use.cs".to_string(), named(source)),
    ];
    for (name, code) in others {
        files.retain(|(n, _)| n != name);
        files.push((name.to_string(), named(code)));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(n, c)| (n.as_str(), c.as_str()))
        .collect();
    run(&files)
}

type Calls = BTreeSet<(String, String)>;

/// `(caller, target)` of every call written in Use.cs, a method as
/// `Type.Method`.
fn use_calls_with(source: &str, others: &[(&str, &str)]) -> Calls {
    let result = extract_with(source, others);
    let owners = owners(&result);
    let name = |id: &Value| {
        let id = id.as_str().unwrap();
        let label = label_of(&result, id);
        format!(
            "{}{}",
            owners.get(id).map_or("", String::as_str),
            label.strip_suffix("()").unwrap_or(&label)
        )
    };
    edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && e["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with("Use.cs"))
        })
        .map(|e| (name(&e["source"]), name(&e["target"])))
        .collect()
}

fn use_calls(source: &str) -> Calls {
    use_calls_with(source, &[])
}

fn set(expected: &[(&str, &str)]) -> Calls {
    expected
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn has(found: &Calls, caller: &str, target: &str) -> bool {
    found.contains(&(caller.to_string(), target.to_string()))
}

#[test]
fn initializer_call_is_credited_to_the_type() {
    for member in [
        "Helper f = Helper.Make();",
        "private static readonly Helper F = Helper.Make();",
        "Helper a, b = /* why */ Helper.Make();",
        "public Helper P { get; set; } = Helper.Make();",
        "public static Helper P { get; } = Helper.Make();",
        "event System.Action E = () => Helper.Make();",
        "System.Func<Helper> f = () => { return Helper.Make(); };",
        "System.Lazy<Helper> f = new System.Lazy<Helper>(() => Helper.Make());",
        "Helper[] f = { Helper.Make() };",
        "Box f = new(Helper.Make());",
    ] {
        for kind in ["class", "struct", "record"] {
            let found = use_calls(&format!(
                "public {kind} C {{ {member} }}\npublic class Box {{ }}\n"
            ));
            assert!(
                has(&found, "C", "Helper.Make"),
                "{kind} {member}: {found:?}"
            );
        }
    }
}

#[test]
fn static_interface_field_and_each_declarator() {
    assert_eq!(
        use_calls("interface I { static Helper F = Helper.Make(); }"),
        set(&[("I", "Helper.Make")])
    );
    assert_eq!(
        use_calls(
            "class C {\n  static int F() { return 1; }\n  static int G() { return 1; }\n  int a = F(), b, c = G();\n}"
        ),
        set(&[("C", "C.F"), ("C", "C.G")])
    );
}

#[test]
fn new_links_the_type_and_the_matching_constructor() {
    let result = extract_with("class C { Helper h = new Helper(3); }", &[]);
    let c = id_of(&result, "C");
    let targets: BTreeSet<(String, Option<i64>)> = target_ids_from(&result, &c, "calls")
        .iter()
        .map(|id| {
            let n = nodes(&result).iter().find(|n| n["id"] == *id).unwrap();
            (label_of(&result, id), n["metadata"]["arity"].as_i64())
        })
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from([("Helper".into(), None), (".Helper()".into(), Some(1))])
    );
}

#[test]
fn type_parameter_field_is_walked() {
    let found = use_calls("class C<T> { static T Mk() { return default; } T t = Mk(); }");
    let targets: BTreeSet<&str> = found
        .iter()
        .map(|(_, t)| t.rsplit('.').next().unwrap())
        .collect();
    assert_eq!(targets, BTreeSet::from(["Mk"]));
}

#[test]
fn unqualified_call_prefers_the_types_own_method() {
    let found = use_calls(
        "class Own { static int Load() { return 1; } int a = Load(); }\nclass Outer { static int Open() { return 1; } class Inner { int a = Open(); } }\nclass Parent { protected static int Init() { return 1; } }\nclass Child : Parent { int a = Init(); }\nclass Last {\n  static int Load() { return 1; }\n  static int Open() { return 1; }\n  static int Init() { return 1; }\n}",
    );
    assert_eq!(
        found,
        set(&[
            ("Own", "Own.Load"),
            ("Inner", "Outer.Open"),
            ("Child", "Parent.Init")
        ])
    );
}

#[test]
fn receivers_are_typed_by_fields_and_primary_parameters_and_locals() {
    assert_eq!(
        use_calls(
            "class A { static Helper h; int a = h.Run(); }\nclass B(Other o) { int b = o.Run(); }"
        ),
        set(&[("A", "Helper.Run"), ("B", "Other.Run")])
    );
    assert!(has(
        &use_calls(
            "class C {\n  System.Func<int> f = () => { var o = new Other(); return o.Run(); };\n}"
        ),
        "C",
        "Other.Run"
    ));
}

#[test]
fn lambda_parameter_is_not_the_field_it_hides() {
    for value in [
        "x => x.Run()",
        "(x) => x.Run()",
        "(Other x) => x.Run()",
        "delegate(Other x) { return x.Run(); }",
    ] {
        let found = use_calls(&format!(
            "class C {{ static Helper x; System.Func<Other, int> f = {value}; }}"
        ));
        assert!(!has(&found, "C", "Helper.Run"), "{value}: {found:?}");
    }
    assert_eq!(
        use_calls(
            "class C {\n  static Helper x;\n  void In() { System.Func<Other, int> f = delegate(Other x) { return x.Run(); }; }\n  void Out() { x.Run(); System.Action<Other> f = delegate(Other x) { }; }\n}"
        ),
        set(&[("C.In", "Other.Run"), ("C.Out", "Helper.Run")])
    );
}

#[test]
fn this_field_is_not_the_parameter_or_local_of_that_name() {
    for body in [
        "delegate(Other x) { this.x.Run(); }",
        "delegate(int x) { this.x.Run(); }",
        "delegate(Other[] xs) { foreach (var o in this.xs) o.Run(); }",
    ] {
        assert_eq!(
            use_calls(&format!(
                "class C {{\n  Helper x; Helper[] xs;\n  void M() {{ object f = {body}; }}\n}}"
            )),
            set(&[("C.M", "Helper.Run")]),
            "{body}"
        );
    }
    for member in [
        "C(Helper x) { this.x.Run(); }",
        "C(Other x) { this.x.Run(); }",
        "C() { object f = delegate(Other x) { this.x.Run(); }; }",
    ] {
        assert_eq!(
            use_calls_with(
                &format!("class C : Base {{ {member} }}"),
                &[("Base.cs", "class Base { protected Helper x; }")]
            ),
            set(&[("C.C", "Helper.Run")]),
            "{member}"
        );
    }
    for member in [
        "int a = Q() is Other x ? this.x.Run() : 0;",
        "int M() => Q() is Other x ? this.x.Run() : 0;",
        "void M(Other x) { this.x.Run(); }",
        "void M() { var x = new Other(); this.x.Run(); }",
    ] {
        let found = use_calls(&format!("class C {{ Helper x; {member} }}"));
        assert!(found.iter().any(|(_, t)| t == "Helper.Run"), "{member}");
        assert!(!found.iter().any(|(_, t)| t == "Other.Run"), "{member}");
    }
}

#[test]
fn accessor_locals_and_patterns_are_not_the_field_of_that_name() {
    for member in [
        "int P { get { var svc = new Other(); return svc.Run(); } }",
        "int this[int i] { get { Other svc = null; return svc.Run(); } }",
        "int P { set { System.Func<Other, int> f = svc => svc.Run(); } }",
    ] {
        let found = use_calls(&format!("class C {{ Helper svc; {member} }}"));
        assert!(!found.iter().any(|(_, t)| t == "Helper.Run"), "{member}");
    }
    assert!(!has(
        &use_calls("class C { Helper v; int P => Q() is Other v ? v.Run() : 0; }"),
        "P",
        "Helper.Run"
    ));
    assert_eq!(
        use_calls(
            "class C {\n  Helper v;\n  public int P { get => v.Run(); set { } } = L(() => { Other v = null; return v.Run(); });\n}"
        ),
        set(&[("P", "Helper.Run"), ("C", "Other.Run")])
    );
}

#[test]
fn partial_type_calls_its_own_method_in_the_other_file() {
    let unused = "partial class Unused { }";
    let cart = ("Orders/Use.cs", "partial class Cart { int n = Load(); }");
    for (neighbour, method) in [("Invoice", "Load"), ("Unrelated", "Other")] {
        for overload in ["", "static int Load(int n) => n; "] {
            let invoice = format!("class {neighbour} {{ public static int {method}() => 1; }}");
            let generated = format!("partial class Cart {{ static int Load() => 1; {overload}}}");
            assert_eq!(
                use_calls_with(
                    unused,
                    &[
                        cart,
                        ("Orders/Invoice.cs", &invoice),
                        ("Generated/Cart.g.cs", &generated)
                    ]
                ),
                set(&[("Cart", "Cart.Load")]),
                "{neighbour} {overload}"
            );
        }
    }
    assert_eq!(
        use_calls_with(
            unused,
            &[
                cart,
                (
                    "Orders/Invoice.cs",
                    "class Invoice { public static int Load() => 1; }"
                ),
                (
                    "Generated/Cart.g.cs",
                    "partial class Cart { static int Load(int a = 1) => a; static int Load(int a = 1, int b = 2) => b; }"
                ),
            ]
        ),
        set(&[("Cart", "Cart.Load")])
    );
}

#[test]
fn lambda_binding_does_not_hide_the_field_outside_the_lambda() {
    for lambda in [
        "x => x.Run()",
        "(x) => x.Run()",
        "(Other x) => x.Run()",
        "delegate(Other x) { return x.Run(); }",
        "() => { Other x = null; return x.Run(); }",
    ] {
        let found = use_calls(&format!(
            "class C {{ static Helper x; object f = T.Of({lambda}, x.Run()); }}"
        ));
        // An untyped parameter types nothing, and still hides the field.
        let expected = if lambda.contains("Other") {
            set(&[("C", "Helper.Run"), ("C", "Other.Run")])
        } else {
            set(&[("C", "Helper.Run")])
        };
        assert_eq!(found, expected, "{lambda}");
    }
    assert_eq!(
        use_calls(
            "class C {\n  Helper x;\n  void Typed() { x.Run(); System.Func<Other, int> f = (Other x) => x.Run(); }\n  void Untyped() { x.Run(); System.Func<Other, int> f = (x) => x.Run(); }\n}"
        ),
        set(&[
            ("C.Typed", "Helper.Run"),
            ("C.Typed", "Other.Run"),
            ("C.Untyped", "Helper.Run")
        ])
    );
}

#[test]
fn pattern_variable_is_not_the_field_outside_its_branch() {
    for value in [
        "Q() switch { Other x => 1, _ => x.Run() }",
        "L(() => { switch (Q()) { case Other x: return 1; default: return x.Run(); } })",
        "L(() => { while (Q() is Other x) { } return x.Run(); })",
    ] {
        let found = use_calls(&format!("class C {{ static Helper x; int a = {value}; }}"));
        assert!(!has(&found, "C", "Other.Run"), "{value}: {found:?}");
    }
}

#[test]
fn accessors_and_constructors_keep_their_own_calls() {
    assert_eq!(
        use_calls(
            "class C {\n  public Helper Q => Helper.Make();\n  public Helper R { get { return Helper.Make(); } }\n  public C() { Helper.Make(); }\n}"
        ),
        set(&[
            ("Q", "Helper.Make"),
            ("R", "Helper.Make"),
            ("C.C", "Helper.Make")
        ])
    );
    assert_eq!(
        use_calls(
            "class C {\n  const int K = 3; string s = nameof(Helper); int[] z = { 1, 2 }; int u; Helper n = null;\n}"
        ),
        Calls::new()
    );
}

#[test]
fn built_graph_keeps_the_method_edge_to_the_types_own_method() {
    let mut result = extract_with("class C { static int F() { return 1; } int a = F(); }", &[]);
    let (c, f) = (id_of(&result, "C"), id_of(&result, ".F()"));
    let mut messages = graphicle::build::Diagnostics::default();
    let graph = graphicle::build::build_from_json(&mut result, true, None, &mut messages)
        .unwrap()
        .to_node_link("links");
    let relations: Vec<&str> = edges(&graph)
        .iter()
        .filter(|e| e["source"] == c.as_str() && e["target"] == f.as_str())
        .map(|e| e["relation"].as_str().unwrap())
        .collect();
    assert_eq!(relations, ["method"]);
}

#[test]
fn an_edited_type_resolves_its_initializers_against_unchanged_files() {
    // The fields are of built-in types: a C# type reference into an unchanged
    // file is another matter, which upstream's update leaves on a stub too.
    let source = "namespace App;\nclass C { object a = Helper.Make(); int b = Count(); static int Count() { return 1; } }\n";
    let edited = format!("{source}// edited\n");
    let (_, edges) = matches_full_build(
        &[("Helper.cs", HELPER), ("Use.cs", source)],
        &[&[("Use.cs", Some(&edited))]],
    );
    assert_eq!(
        edges.iter().filter(|e| e.2 == "calls").count(),
        2,
        "{edges:?}"
    );
}
