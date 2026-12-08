// Adapted from Graphify 0.9.105 to 0.9.127, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_csharp_extension_resolution.py,
// tests/csharp_extension_harness.py, tests/test_csharp_extension_metadata.py,
// tests/test_csharp_extension_keyword_types.py,
// tests/test_csharp_receiver_type_names.py
//! C# extension-method calls (#4828) bind to their declaration when the C#
//! rules prove it, and nothing binds otherwise; receivers typed `_Pair`,
//! `pair` or a keyword type are typed too (#5174).
use serde_json::Value;
use std::path::PathBuf;

/// Extract a corpus of `(name, text)` files.
fn corpus(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths: Vec<PathBuf> = vec![];
    for (name, text) in files {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        paths.push(path);
    }
    graphicle::api::extract(
        &paths,
        &graphicle::api::ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

/// The 1-based line of the file holding `marker`.
fn line_of(files: &[(&str, &str)], marker: &str) -> (String, usize) {
    for (name, text) in files {
        for (i, line) in text.lines().enumerate() {
            if line.contains(&format!("{marker}\n")) || line.trim_end().ends_with(marker) {
                return (name.to_string(), i + 1);
            }
        }
    }
    panic!("no marker {marker}")
}

/// The call edges a call site (`marker`) has, as target declaration lines
/// `(file, line)`.
fn targets(data: &Value, files: &[(&str, &str)], marker: &str) -> Vec<(String, usize)> {
    let (file, line) = line_of(files, marker);
    let nodes = data["nodes"].as_array().unwrap();
    let node = |id: &str| nodes.iter().find(|n| n["id"] == id);
    data["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter(|e| {
            e["source_file"].as_str().unwrap_or("").ends_with(&file)
                && e["source_location"] == format!("L{line}")
        })
        .filter_map(|e| {
            let n = node(e["target"].as_str()?)?;
            let sf = n["source_file"].as_str()?;
            let name = sf.rsplit(['/', '\\']).next()?.to_string();
            let line = n["source_location"]
                .as_str()?
                .trim_start_matches('L')
                .parse()
                .ok()?;
            Some((name, line))
        })
        .collect()
}

fn binds(files: &[(&str, &str)], call: &str, decl: &str) -> bool {
    let data = corpus(files);
    targets(&data, files, call).contains(&line_of(files, decl))
}

fn binds_nothing_extension(files: &[(&str, &str)], call: &str) -> bool {
    let data = corpus(files);
    let decls: Vec<(String, usize)> = ["// D1", "// D2", "// D3"]
        .iter()
        .filter(|m| files.iter().any(|(_, t)| t.contains(*m)))
        .map(|m| line_of(files, m))
        .collect();
    !targets(&data, files, call)
        .iter()
        .any(|t| decls.contains(t))
}

const ISSUE: [(&str, &str); 2] = [
    (
        "Ext.cs",
        "namespace Ext {\n  public static class StringExtensions {\n    public static string Mask(this string s, char m = '*') { return s; } // D1\n  }\n}\n",
    ),
    (
        "Svc.cs",
        "using Ext;\npublic class Svc {\n  public string A(string s) { return s.Mask(); } // E1\n  public string B(long v) { return v.ToString().Mask(); } // E2\n}\n",
    ),
];

#[test]
fn issue_repro_binds_typed_and_chained_receivers() {
    assert!(binds(&ISSUE, "// E1", "// D1"));
    assert!(binds(&ISSUE, "// E2", "// D1"));
}

#[test]
fn extension_declaration_records_its_facts() {
    let data = corpus(&ISSUE);
    let node = data["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == ".Mask()")
        .unwrap()
        .clone();
    let meta = &node["metadata"];
    assert_eq!(meta["extension"], true, "{node}");
    assert_eq!(meta["extended_type"], "string", "{node}");
    assert_eq!(meta["extended_type_arity"], 0, "{node}");
    assert_eq!(meta["arity"], 2, "{node}");
    assert_eq!(meta["min_arity"], 0, "{node}");
    assert!(meta.get("extended_is_type_param").is_none(), "{node}");
}

const DOMAIN: [(&str, &str); 2] = [
    (
        "Model.cs",
        "namespace App {\n  public class Widget { }\n  public static class WidgetExtensions {\n    public static void Paint(this Widget w) { } // D1\n    public static void Paint(this Widget w, int c) { } // D2\n  }\n}\n",
    ),
    (
        "Use.cs",
        "using App;\nnamespace App {\n  public class Painter {\n    public void Run(Widget w) {\n      w.Paint(); // E1\n      w.Paint(3); // E2\n    }\n  }\n}\n",
    ),
];

#[test]
fn typed_receiver_binds_the_overload_by_argument_count() {
    assert!(binds(&DOMAIN, "// E1", "// D1"));
    assert!(binds(&DOMAIN, "// E2", "// D2"));
    let data = corpus(&DOMAIN);
    let edges: Vec<&Value> = data["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && e["source_file"].as_str().unwrap().ends_with("Use.cs")
        })
        .collect();
    assert_eq!(edges.len(), 2, "{edges:?}");
    for e in edges {
        assert_eq!(e["confidence"], "INFERRED");
        assert_eq!(e["confidence_score"], 0.85);
        assert_eq!(e["context"], "call");
    }
}

#[test]
fn base_class_and_interface_receivers_bind() {
    let files = [
        (
            "Domain.cs",
            "namespace App {\n  public class Animal { }\n  public class Dog : Animal { }\n  public interface IStore { }\n  public class SqlStore : IStore { }\n  public static class Exts {\n    public static void Speak(this Animal a) { } // D1\n    public static void SaveStore(this IStore s) { } // D2\n  }\n}\n",
        ),
        (
            "UseApp.cs",
            "using App;\nnamespace App {\n  public class Svc {\n    public void A(Dog d) { d.Speak(); } // E1\n    public void B(SqlStore s) { s.SaveStore(); } // E2\n  }\n}\n",
        ),
    ];
    assert!(binds(&files, "// E1", "// D1"));
    assert!(binds(&files, "// E2", "// D2"));
}

#[test]
fn unresolved_base_ambiguity_and_scope_bind_nothing() {
    let poison = [
        (
            "W.cs",
            "namespace App {\n  public class W : ThirdParty.Base { }\n  public static class WExt {\n    public static void Reset(this W w) { } // D1\n  }\n}\n",
        ),
        (
            "Use.cs",
            "using App;\nnamespace App {\n  public class U {\n    public void A(W w) { w.Reset(); } // E1\n  }\n}\n",
        ),
    ];
    assert!(binds_nothing_extension(&poison, "// E1"));
    let ambiguous = [
        ("Common.cs", "public class Thing { }\n"),
        (
            "A.cs",
            "namespace N1 { public static class X1 {\n  public static void Go(this Thing t) { } // D1\n} }\n",
        ),
        (
            "B.cs",
            "namespace N2 { public static class X2 {\n  public static void Go(this Thing t) { } // D2\n} }\n",
        ),
        (
            "Use.cs",
            "using N1;\nusing N2;\npublic class U {\n  public void Run(Thing o) { o.Go(); } // E1\n}\n",
        ),
    ];
    assert!(binds_nothing_extension(&ambiguous, "// E1"));
    let out_of_scope = [
        (
            "Other.cs",
            "namespace Other {\n  public static class OExt {\n    public static void Secret(this App.Widget w) { } // D1\n  }\n}\n",
        ),
        ("Model.cs", "namespace App { public class Widget { } }\n"),
        (
            "Use.cs",
            "using App;\nnamespace App {\n  public class U { public void Run(Widget w) { w.Secret(); } // E1\n  }\n}\n",
        ),
    ];
    assert!(binds_nothing_extension(&out_of_scope, "// E1"));
}

#[test]
fn inner_namespace_wins_and_instance_member_wins() {
    let inner = [
        (
            "Outer.cs",
            "namespace N {\n  public class Thing { }\n  public static class OuterExt {\n    public static void Go(this Thing t) { } // D1\n  }\n}\n",
        ),
        (
            "Inner.cs",
            "namespace N.Inner { public static class InnerExt {\n  public static void Go(this Thing t) { } // D2\n} }\n",
        ),
        (
            "Use.cs",
            "using N;\nnamespace N.Inner {\n  public class U { public void Run(Thing o) { o.Go(); } // E1\n  }\n}\n",
        ),
    ];
    assert!(binds(&inner, "// E1", "// D2"));
    assert!(!binds(&inner, "// E1", "// D1"));
    let instance = [(
        "Cache.cs",
        "namespace App {\n  public class Cache {\n    public object GetValue() { return null; } // D1\n  }\n  public static class CacheExt {\n    public static object GetValue(this Cache c) { return c; } // D2\n  }\n  public class U {\n    public object Run(Cache c) { return c.GetValue(); } // E1\n  }\n}\n",
    )];
    assert!(binds(&instance, "// E1", "// D1"));
    assert!(!binds(&instance, "// E1", "// D2"));
}

#[test]
fn arity_optional_and_params_pick_the_declaration() {
    let files = [(
        "Arity.cs",
        "namespace App {\n  public class W { }\n  public static class E {\n    public static void Log(this W w) { } // D1\n    public static void Log(this W w, int n) { } // D2\n    public static void Opt(this W w, int a, int b = 0) { } // D3\n    public static void Many(this W w, params object[] rest) { } // D4\n  }\n  public class U {\n    public void C1(W w) { w.Log(); } // E1\n    public void C2(W w) { w.Log(1); } // E2\n    public void C3(W w) { w.Opt(1); } // E3\n    public void C4(W w) { w.Opt(1, 2); } // E4\n    public void C5(W w) { w.Many(); } // E5\n    public void C6(W w) { w.Many(1, 2, 3); } // E6\n    public void C7(W w) { w.Opt(); } // F1\n    public void C8(W w) { w.Log(1, 2); } // F2\n  }\n}\n",
    )];
    let data = corpus(&files);
    for (call, decl) in [
        ("// E1", "// D1"),
        ("// E2", "// D2"),
        ("// E3", "// D3"),
        ("// E4", "// D3"),
        ("// E5", "// D4"),
        ("// E6", "// D4"),
    ] {
        assert!(
            targets(&data, &files, call).contains(&line_of(&files, decl)),
            "{call}"
        );
    }
    for call in ["// F1", "// F2"] {
        assert!(targets(&data, &files, call).is_empty(), "{call}");
    }
}

#[test]
fn out_of_corpus_receivers_bind_through_the_guarded_rung() {
    let files = [
        (
            "Ext.cs",
            "namespace App {\n  public static class StringExt {\n    public static string Mask(this string s) { return s; } // D1\n    public static int Twice(this int i) { return i * 2; } // D2\n  }\n  public static class HttpExt {\n    public static string GetJson(this System.Net.Http.HttpClient c) { return \"\"; } // D3\n  }\n}\n",
        ),
        (
            "Use.cs",
            "using App;\nusing System.Net.Http;\nnamespace App {\n  public class U {\n    public string A(string s) { return s.Mask(); } // E1\n    public int B(int i) { return i.Twice(); } // E2\n    public string C(HttpClient c) { return c.GetJson(); } // E3\n  }\n}\n",
        ),
    ];
    let data = corpus(&files);
    for (call, decl) in [("// E1", "// D1"), ("// E2", "// D2"), ("// E3", "// D3")] {
        assert!(
            targets(&data, &files, call).contains(&line_of(&files, decl)),
            "{call}"
        );
    }
    for e in data["edges"].as_array().unwrap() {
        if e["relation"] == "calls" && e["source_file"].as_str().unwrap().ends_with("Use.cs") {
            assert_eq!(e["confidence_score"], 0.75, "{e}");
        }
    }
}

#[test]
fn a_bcl_member_name_on_an_undeclared_type_is_not_bound() {
    let files = [
        (
            "E.cs",
            "public static class ObjExt {\n  public static object GetValue(this object o) { return o; } // D1\n  public static object GetValue(this object o, object idx) { return o; } // D2\n}\n",
        ),
        (
            "U.cs",
            "using System.Reflection;\npublic class U {\n  public object A(PropertyInfo p) { return p.GetValue(null); } // E1\n}\n",
        ),
    ];
    assert!(binds_nothing_extension(&files, "// E1"));
}

#[test]
fn a_concrete_class_named_t_wins_over_an_open_generic() {
    let files = [
        (
            "T.cs",
            "public class T { }\npublic static class TExt {\n  public static void Go(this T t) { } // D1\n}\npublic static class GenExt {\n  public static void Go<T>(this T t) { } // D2\n}\n",
        ),
        (
            "U.cs",
            "public class U {\n  public void A(T t) { t.Go(); } // E1\n}\n",
        ),
    ];
    assert!(binds(&files, "// E1", "// D1"));
    assert!(!binds(&files, "// E1", "// D2"));
}

/// #5174: `bool` matches `this Boolean`, and `c.Value.Ext()` on a `char? c`
/// field is `Nullable<char>.Value`, typed `char`.
#[test]
fn keyword_types_match_their_system_types() {
    let files = [
        (
            "Ext.cs",
            "using System;\nnamespace App {\n  public static class BoolExt {\n    public static bool Flip(this Boolean b) { return !b; } // D1\n    public static bool IsWs(this char c) { return c == ' '; } // D2\n  }\n}\n",
        ),
        (
            "Use.cs",
            "namespace App {\n  public class U {\n    private bool _flag;\n    private char? _c;\n    public bool A() { return _flag.Flip(); } // E1\n    public bool B() { return _c.Value.IsWs(); } // E2\n  }\n}\n",
        ),
    ];
    assert!(binds(&files, "// E1", "// D1"));
    assert!(binds(&files, "// E2", "// D2"));
}

/// #5174: a field typed `_Pair` or `pair` types its receiver, and a call
/// on an undeclared `pair` names the type.
#[test]
fn lowercase_and_underscore_type_names_type_their_receivers() {
    let files = [(
        "P.cs",
        "namespace App {\n  public class _Pair {\n    public void Swap() { } // D1\n    public static _Pair Make() { return null; } // D2\n  }\n  public class pair {\n    public static pair Create() { return null; } // D3\n  }\n  public class U {\n    private _Pair _field;\n    public void A() { _field.Swap(); } // E1\n    public void B() { _Pair.Make(); } // E2\n    public void C() { pair.Create(); } // E3\n  }\n}\n",
    )];
    let data = corpus(&files);
    for (call, decl) in [("// E1", "// D1"), ("// E2", "// D2"), ("// E3", "// D3")] {
        assert!(
            targets(&data, &files, call).contains(&line_of(&files, decl)),
            "{call}: {}",
            data["edges"]
        );
    }
}
