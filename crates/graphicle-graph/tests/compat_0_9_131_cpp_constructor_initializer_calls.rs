// Adapted from Graphify 0.9.131 (eed8c4d2, #6131), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_cpp_constructor_initializer_calls.py
//! C++: calls in a constructor's member-initializer list belong to the
//! constructor, also for a function-try-block constructor; names declared
//! in the list stay local, the body keeps its own locals, and overloads
//! sharing one id keep their own parameters.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Calls = BTreeSet<(String, String, String)>;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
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

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn calls(files: &[(&str, &str)]) -> Calls {
    let result = run(files);
    let labels: BTreeMap<String, String> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn pairs(calls: &Calls) -> BTreeSet<(String, String)> {
    calls
        .iter()
        .map(|(a, b, _)| (a.clone(), b.clone()))
        .collect()
}

fn free() -> String {
    [
        "f_base",
        "f_field",
        "f_body",
        "f_deleg",
        "f_brace",
        "f_lambda",
        "f_out",
        "f_tmpl",
        "f_try",
        "f_handler",
    ]
    .iter()
    .map(|name| format!("int {name}() {{ return 0; }}\n"))
    .collect()
}

#[test]
fn initializer_list_calls_belong_to_the_constructor() {
    let cases: [(&str, &[(&str, &str)]); 7] = [
        (
            "struct Base { Base(int) {} };\nstruct A : Base { A() : Base(f_base()), v(f_field()) { f_body(); } int v; };\n",
            &[
                (".A()", "f_base()"),
                (".A()", "f_field()"),
                (".A()", "f_body()"),
            ],
        ),
        (
            "struct B { B(int); B() : B(f_deleg()) {} };\n",
            &[(".B()", "f_deleg()")],
        ),
        (
            "struct C { C() : w{f_brace()} {} int w; };\n",
            &[(".C()", "f_brace()")],
        ),
        (
            "struct F { F() : v([] { return f_lambda(); }()) {} int v; };\n",
            &[(".F()", "f_lambda()")],
        ),
        (
            "struct G { G(); int v; };\nG::G() : v(f_out()) {}\n",
            &[("G::G()", "f_out()")],
        ),
        (
            "template <class U> struct Box { Box(); int q; };\ntemplate <class U> Box<U>::Box() : q(f_tmpl()) {}\n",
            &[("Box<U>::Box()", "f_tmpl()")],
        ),
        (
            "struct H { H(); int v; };\nH::H() try : v(f_try()) {} catch (...) { f_handler(); }\n",
            &[("H::H()", "f_try()"), ("H::H()", "f_handler()")],
        ),
    ];
    for (code, expected) in cases {
        let source = free() + code;
        let found = pairs(&calls(&[("a.cpp", source.as_str())]));
        for (a, b) in expected {
            assert!(
                found.contains(&(a.to_string(), b.to_string())),
                "{code}: missing {a} -> {b} in {found:?}"
            );
        }
    }
}

#[test]
fn an_initializer_call_keeps_its_own_line() {
    let code = free() + "struct G { G(); int v; };\nG::G()\n    : v(f_out())\n{}\n";
    let line = code.lines().position(|l| l == "    : v(f_out())").unwrap() + 1;
    let calls = calls(&[("a.cpp", code.as_str())]);
    let want = (
        "G::G()".to_string(),
        "f_out()".to_string(),
        format!("L{line}"),
    );
    assert!(calls.contains(&want), "{calls:?}");
}

#[test]
fn a_member_call_on_a_constructor_parameter_resolves_across_files() {
    let calls = calls(&[
        ("helper.hpp", "class Helper { public: int make(); };\n"),
        (
            "a.cpp",
            "#include \"helper.hpp\"\nstruct D { D(Helper& h) : v(h.make()) {} int v; };\n",
        ),
    ]);
    assert!(
        pairs(&calls).contains(&(".D()".to_string(), ".make()".to_string())),
        "{calls:?}"
    );
}

#[test]
fn a_member_function_called_in_the_list_resolves_to_the_class() {
    let calls = calls(&[(
        "a.cpp",
        "struct E { E() : v(own()) {} int own(); int v; };\n",
    )]);
    assert!(
        pairs(&calls).contains(&(".E()".to_string(), ".own()".to_string())),
        "{calls:?}"
    );
}

#[test]
fn a_callable_parameter_called_in_the_list_is_not_the_global_function() {
    let calls = calls(&[(
        "a.cpp",
        "#include <functional>\nint make() { return 1; }\nstruct P { P(std::function<int()> make) : v(make()) {} int v; };\n",
    )]);
    assert!(!calls.iter().any(|c| c.0 == ".P()"), "{calls:?}");
}

#[test]
fn a_member_named_like_a_function_is_not_a_call() {
    let calls = calls(&[(
        "a.cpp",
        "int v() { return 1; }\nstruct S { S() : v(2) {} int v; };\n",
    )]);
    assert!(!calls.iter().any(|c| c.0 == ".S()"), "{calls:?}");
}

#[test]
fn the_body_keeps_its_own_local_callables() {
    let code = free()
        + "int make() { return 1; }\nstruct S { S() : v(f_field()) { auto make = [] { return 0; }; v = make(); } int v; };\n";
    let found = pairs(&calls(&[("a.cpp", code.as_str())]));
    assert!(
        found.contains(&(".S()".to_string(), "f_field()".to_string())),
        "{found:?}"
    );
    assert!(
        !found.contains(&(".S()".to_string(), "make()".to_string())),
        "{found:?}"
    );
}

#[test]
fn an_overload_keeps_its_own_parameters() {
    for member in [
        "Slice(const std::string& s) : data_(s.data()) {}",
        "Slice(const std::string& s) { data_ = s.data(); }",
    ] {
        let header = format!(
            "#include <string>\nclass Slice {{\n public:\n  {member}\n  Slice(const char* s) : data_(s) {{}}\n  const char* data() const {{ return data_; }}\n private:\n  const char* data_;\n}};\n"
        );
        let found = pairs(&calls(&[("a.h", header.as_str())]));
        assert!(
            !found.contains(&(".Slice()".to_string(), ".data()".to_string())),
            "{member}: {found:?}"
        );
    }
}

#[test]
fn a_local_typed_in_one_overload_still_resolves() {
    let found = pairs(&calls(&[
        ("w.hpp", "class Writer { public: void Append(int); };\n"),
        (
            "a.cpp",
            "#include \"w.hpp\"\nvoid run(int n) { Writer w; w.Append(n); }\nvoid run(const char* s) { int w = 0; (void)s; (void)w; }\n",
        ),
    ]));
    assert!(
        found.contains(&("run()".to_string(), ".Append()".to_string())),
        "{found:?}"
    );
}

#[test]
fn a_name_declared_in_the_list_is_local() {
    for ctor in [
        "S() : v(apply([](auto make) { return make(); })) {}",
        "S() : v([make = 3] { return make(); }()) {}",
    ] {
        let code = format!(
            "int make() {{ return 0; }}\ntemplate <class F> int apply(F f);\nstruct S {{ {ctor} int v; }};\n"
        );
        let calls = calls(&[("a.cpp", code.as_str())]);
        assert!(!calls.iter().any(|c| c.0 == ".S()"), "{ctor}: {calls:?}");
    }
}

#[test]
fn a_lambda_parameter_in_the_list_hides_a_field() {
    let result = run(&[
        (
            "h.hpp",
            "class Helper { public: int make(); };\nclass Other { public: int make(); };\n",
        ),
        (
            "a.cpp",
            "#include \"h.hpp\"\ntemplate <class F> int apply(F f);\nstruct S { Helper h; S() : v(apply([](Other& h) { return h.make(); })) {} int v; };\n",
        ),
    ]);
    let nodes: BTreeMap<&str, &Value> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let targets: BTreeSet<(String, String)> = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && nodes[e["source"].as_str().unwrap()]["label"] == ".S()"
        })
        .map(|e| {
            let t = nodes[e["target"].as_str().unwrap()];
            (
                t["label"].as_str().unwrap_or("").to_string(),
                t["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from([(".make()".to_string(), "L2".to_string())])
    );
}
