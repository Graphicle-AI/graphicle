// Adapted from Graphify 0.9.126 (8d42c619, #4573), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_vbnet_extractor.py
//! VB.NET cross-file calls (#4570): Module members called unqualified or by
//! name, typed locals, base classes and C# types. VB scoping decides: the
//! caller's own type and bases hide a Module member, two in-scope Modules
//! are ambiguous, a Module is in scope only through its namespace, and a
//! field, property, event, nested type or local delegate of the name hides
//! it. A bound VB -> C# call survives the build's cross-language filter; a
//! C# bare name matched to a VB Module member does not.
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, build_from_json};
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

type Calls = BTreeSet<(String, String)>;

fn extract_files(root: &Path, files: &[(&str, &str)]) -> Value {
    let mut paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    paths.sort();
    extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.to_path_buf()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn tmp() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn nodes(result: &Value) -> &Vec<Value> {
    result["nodes"].as_array().unwrap()
}

fn edges(result: &Value) -> &Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
}

fn label(node: &Value) -> String {
    node["label"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('.')
        .to_string()
}

fn file_name(node: &Value) -> String {
    let source = node["source_file"].as_str().unwrap_or("");
    Path::new(source)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The one node with this label (a leading `.` ignored) in that file.
fn node_id(result: &Value, name: &str, file: &str) -> String {
    let hits = nodes(result)
        .iter()
        .filter(|n| label(n) == name && n["source_file"].as_str().unwrap_or("").ends_with(file))
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "{name} in {file}: {hits:?}");
    hits[0].clone()
}

fn call_edges(result: &Value, caller: &str, file: &str) -> Vec<Value> {
    let source = node_id(result, caller, file);
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["source"] == source.as_str())
        .cloned()
        .collect()
}

/// (label, file name) of everything the caller has a `calls` edge to.
fn calls(result: &Value, caller: &str, file: &str) -> Calls {
    let by_id = nodes(result)
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    call_edges(result, caller, file)
        .iter()
        .map(|e| {
            let target = by_id[e["target"].as_str().unwrap()];
            (label(target), file_name(target))
        })
        .collect()
}

/// (label, file name) of everything the caller calls in the BUILT graph:
/// the cross-language phantom filter runs there, not in extract.
fn graph_calls(result: &Value, caller: &str, file: &str, root: &Path) -> Calls {
    let source = node_id(result, caller, file);
    let mut d = Diagnostics::default();
    let graph = build_from_json(&mut result.clone(), true, None, &mut d).unwrap();
    let path = root.join("graph.json");
    let communities: graphicle::cluster::Communities = vec![];
    graphicle::export::to_json(
        &graph,
        &communities,
        &path,
        &graphicle::export::JsonOptions::default(),
        &mut d,
    )
    .unwrap();
    let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let by_id = nodes(&stored)
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    edges(&stored)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["source"] == source.as_str())
        .filter(|e| e["target"] != source.as_str())
        .map(|e| {
            let target = by_id[e["target"].as_str().unwrap()];
            (label(target), file_name(target))
        })
        .collect()
}

const MODULE: &str =
    "Public Module Helpers\n Public Sub LogIt(msg As String)\n End Sub\nEnd Module\n";
const WORKER: &str = "Public Class Worker\n Public Sub Save()\n End Sub\nEnd Class\n";

fn caller(body: &str, members: &str, inherits: &str) -> String {
    format!(
        "Public Class Caller\n{inherits}{members} Public Sub Run()\n  {body}\n End Sub\nEnd Class\n"
    )
}

fn pair(name: &str, file: &str) -> (String, String) {
    (name.to_string(), file.to_string())
}

// H1: an unqualified call reaches a Module Sub declared in another file.
#[test]
fn an_unqualified_call_reaches_a_module_sub_in_another_file() {
    let (_d, root) = tmp();
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("Caller.vb", &caller("LogIt(\"x\")", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// H2: a module-qualified call reaches the Module in another file.
#[test]
fn a_module_qualified_call_reaches_a_module_sub_in_another_file() {
    let (_d, root) = tmp();
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("Caller.vb", &caller("Helpers.LogIt(\"x\")", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// H3: a local typed in its declaration statement reaches the type's method.
#[test]
fn a_call_through_a_local_typed_in_its_declaration_reaches_the_types_method() {
    for declaration in ["Dim w As New Worker()", "Dim w As Worker = New Worker()"] {
        let (_d, root) = tmp();
        let body = format!("{declaration}\n  w.Save()");
        let r = extract_files(
            &root,
            &[("Worker.vb", WORKER), ("Caller.vb", &caller(&body, "", ""))],
        );
        assert!(
            calls(&r, "Run()", "Caller.vb").contains(&pair("Save()", "Worker.vb")),
            "{declaration}"
        );
    }
}

// H4: a VB call to a C# static method reaches it.
#[test]
fn a_vb_call_to_a_csharp_static_method_reaches_it() {
    let (_d, root) = tmp();
    let cs = "public static class CsRules {\n    public static bool IsLocked(int id) { return false; }\n}\n";
    let r = extract_files(
        &root,
        &[
            ("CsRules.cs", cs),
            ("Caller.vb", &caller("Dim b = CsRules.IsLocked(1)", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("IsLocked()", "CsRules.cs")));
}

// H5a: the caller's own method wins over a Module's of the same signature.
#[test]
fn the_callers_own_method_wins_over_a_module_method_of_the_same_name() {
    let (_d, root) = tmp();
    let own = " Public Sub LogIt(msg As String)\n End Sub\n";
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("Caller.vb", &caller("LogIt(\"x\")", own, "")),
        ],
    );
    assert_eq!(
        calls(&r, "Run()", "Caller.vb"),
        BTreeSet::from([pair("LogIt()", "Caller.vb")])
    );
}

// H5b: a method inherited from a base class also wins over the Module.
#[test]
fn an_inherited_method_is_never_replaced_by_a_module_method() {
    let (_d, root) = tmp();
    let base = "Public Class BaseC\n Public Sub LogIt(msg As String)\n End Sub\nEnd Class\n";
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("BaseC.vb", base),
            (
                "Caller.vb",
                &caller("LogIt(\"x\")", "", " Inherits BaseC\n"),
            ),
        ],
    );
    assert!(!calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// H5c: a same-named method on the caller's class hides the Module's,
// whatever its arity.
#[test]
fn a_same_named_method_on_the_callers_class_hides_the_module_method_whatever_its_arity() {
    let (_d, root) = tmp();
    let own = " Public Sub LogIt(msg As String, n As Integer)\n End Sub\n";
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("Caller.vb", &caller("LogIt(\"x\")", own, "")),
        ],
    );
    assert!(!calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// H6: two Modules with the same member name are ambiguous: no edge.
#[test]
fn two_modules_declaring_the_same_name_give_no_edge_to_either() {
    for signature in ["msg As String", "msg As String, n As Integer"] {
        let (_d, root) = tmp();
        let second = format!(
            "Public Module Helpers2\n Public Sub LogIt({signature})\n End Sub\nEnd Module\n"
        );
        let r = extract_files(
            &root,
            &[
                ("Helpers.vb", MODULE),
                ("Helpers2.vb", &second),
                ("Caller.vb", &caller("LogIt(\"x\")", "", "")),
            ],
        );
        assert!(calls(&r, "Run()", "Caller.vb").is_empty(), "{signature}");
    }
}

// H7: a late-bound receiver gets no edge to a random same-named method.
#[test]
fn a_call_through_an_object_typed_receiver_binds_to_no_method() {
    let (_d, root) = tmp();
    let decoy = "Public Class Decoy\n Public Sub Save()\n End Sub\nEnd Class\n";
    let r = extract_files(
        &root,
        &[
            ("Worker.vb", WORKER),
            ("Decoy.vb", decoy),
            (
                "Caller.vb",
                &caller("Dim o As Object = New Worker()\n  o.Save()", "", ""),
            ),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").is_empty());
}

// H8: a VB call never binds to a same-named function of another language.
#[test]
fn a_vb_call_never_binds_to_a_same_named_python_function() {
    let (_d, root) = tmp();
    let py = "def LogIt(msg):\n    pass\n\n\ndef logit(msg):\n    pass\n";
    let r = extract_files(
        &root,
        &[
            ("helpers.py", py),
            ("Caller.vb", &caller("LogIt(\"x\")\n  logit(\"x\")", "", "")),
        ],
    );
    assert!(
        calls(&r, "Run()", "Caller.vb")
            .iter()
            .all(|(_, file)| !file.ends_with(".py"))
    );
}

// H9: VB is case-insensitive: every spelling binds to the Module's LogIt.
#[test]
fn the_case_of_a_call_does_not_change_what_it_binds_to() {
    for spelling in ["LogIt", "logit", "LOGIT"] {
        let (_d, root) = tmp();
        let r = extract_files(
            &root,
            &[
                ("Helpers.vb", MODULE),
                ("Caller.vb", &caller(&format!("{spelling}(\"x\")"), "", "")),
            ],
        );
        assert!(
            calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")),
            "{spelling}"
        );
    }
}

// H10: same-file and partial-class calls are unchanged.
#[test]
fn same_file_and_partial_class_calls_keep_their_edges_and_evidence() {
    let (_d, root) = tmp();
    let same_file =
        " Public Sub A_SameFileSelf()\n  B_Target()\n End Sub\n Public Sub B_Target()\n End Sub\n";
    let first =
        "Public Partial Class Counter\n Public Sub Run()\n  Helper()\n End Sub\nEnd Class\n";
    let second = "Partial Public Class Counter\n Private Sub Helper()\n End Sub\nEnd Class\n";
    let r = extract_files(
        &root,
        &[
            (
                "Caller.vb",
                &format!("Public Class Caller\n{same_file}End Class\n"),
            ),
            ("Counter.vb", first),
            ("Counter.Designer.vb", second),
        ],
    );
    let same = call_edges(&r, "A_SameFileSelf()", "Caller.vb");
    assert_eq!(same.len(), 1, "{same:?}");
    assert_eq!(same[0]["confidence"], "EXTRACTED");
    assert!(same[0].get("context").is_none_or(Value::is_null));
    let partial = call_edges(&r, "Run()", "Counter.vb");
    assert_eq!(partial.len(), 1, "{partial:?}");
    assert_eq!(partial[0]["confidence"], "EXTRACTED");
    assert_eq!(partial[0]["context"], "partial_type_call");
    assert_eq!(
        calls(&r, "Run()", "Counter.vb"),
        BTreeSet::from([pair("Helper()", "Counter.Designer.vb")])
    );
}

// H11: C# -> VB keeps resolving.
#[test]
fn a_csharp_call_to_a_vb_module_function_keeps_its_edge() {
    let (_d, root) = tmp();
    let cs = "public class CsCaller {\n    public void G_CsToVb() { Helpers.LogIt(\"x\"); }\n}\n";
    let r = extract_files(&root, &[("Helpers.vb", MODULE), ("CsCaller.cs", cs)]);
    let edges = call_edges(&r, "G_CsToVb()", "CsCaller.cs");
    assert_eq!(edges.len(), 1, "{edges:?}");
    assert_eq!(
        edges[0]["target"],
        node_id(&r, "LogIt()", "Helpers.vb").as_str()
    );
    assert_eq!(edges[0]["confidence"], "EXTRACTED");
}

// H12: a Module in a namespace that is not imported is not in scope.
#[test]
fn an_unqualified_call_does_not_reach_a_module_in_a_namespace_that_is_not_imported() {
    let (_d, root) = tmp();
    let module = format!("Namespace Acme\n{MODULE}End Namespace\n");
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", &module),
            ("Caller.vb", &caller("LogIt(\"x\")", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").is_empty());
}

// H13: an unqualified call never binds to a method of an unrelated class.
#[test]
fn an_unqualified_call_never_binds_to_a_method_of_an_unrelated_class() {
    for (name, body) in [
        ("Worker.vb", WORKER),
        (
            "CsWorker.cs",
            "public class CsWorker {\n    public void Save() { }\n}\n",
        ),
    ] {
        let (_d, root) = tmp();
        let r = extract_files(
            &root,
            &[(name, body), ("Caller.vb", &caller("Save()", "", ""))],
        );
        assert!(calls(&r, "Run()", "Caller.vb").is_empty(), "{name}");
    }
}

// H14: a field or a nested type named like the Module shadows it.
#[test]
fn a_field_named_like_the_module_hides_it() {
    let (_d, root) = tmp();
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            (
                "Caller.vb",
                &caller("Helpers.LogIt(\"x\")", " Private Helpers As Integer\n", ""),
            ),
        ],
    );
    assert!(!calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

#[test]
fn a_nested_class_named_like_the_module_hides_it() {
    let (_d, root) = tmp();
    let nested =
        " Public Class Helpers\n  Public Shared Sub LogIt(msg As String)\n  End Sub\n End Class\n";
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("Caller.vb", &caller("Helpers.LogIt(\"x\")", nested, "")),
        ],
    );
    assert!(!calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// P1: an inferred local, `Dim w = New Worker()`.
#[test]
fn a_call_through_an_inferred_local_reaches_the_types_method() {
    let (_d, root) = tmp();
    let r = extract_files(
        &root,
        &[
            ("Worker.vb", WORKER),
            (
                "Caller.vb",
                &caller("Dim w = New Worker()\n  w.Save()", "", ""),
            ),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("Save()", "Worker.vb")));
}

// P2 (parameter form; the field form is an upstream strict xfail).
#[test]
fn a_call_through_a_parameter_typed_as_the_class_reaches_its_method() {
    let (_d, root) = tmp();
    let r = extract_files(
        &root,
        &[
            ("Worker.vb", WORKER),
            (
                "Caller.vb",
                "Public Class Caller\n Public Sub Run(x As Worker)\n  x.Save()\n End Sub\nEnd Class\n",
            ),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("Save()", "Worker.vb")));
}

// P3: a Module in another namespace reached through Imports.
#[test]
fn an_unqualified_call_reaches_a_module_in_an_imported_namespace() {
    let (_d, root) = tmp();
    let module = format!("Namespace Acme\n{MODULE}End Namespace\n");
    let caller_source = format!("Imports Acme\n{}", caller("LogIt(\"x\")", "", ""));
    let r = extract_files(
        &root,
        &[("Helpers.vb", &module), ("Caller.vb", &caller_source)],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// P3b: a Module in an enclosing namespace needs no Imports.
#[test]
fn an_unqualified_call_reaches_a_module_in_an_enclosing_namespace() {
    let (_d, root) = tmp();
    let module = format!("Namespace Acme\n{MODULE}End Namespace\n");
    let caller_source = format!(
        "Namespace Acme.Sub1\n{}End Namespace\n",
        caller("LogIt(\"x\")", "", "")
    );
    let r = extract_files(
        &root,
        &[("Helpers.vb", &module), ("Caller.vb", &caller_source)],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")));
}

// P4: each cross-file form gives one edge of a known evidence level.
#[test]
fn edge_confidence_of_each_cross_file_form() {
    let cs =
        "public static class CsRules { public static bool IsLocked(int id) { return false; } }\n";
    let unqualified = caller("LogIt(\"x\")", "", "");
    let qualified = caller("Helpers.LogIt(\"x\")", "", "");
    let typed_local = caller("Dim w As New Worker()\n  w.Save()", "", "");
    let csharp_static = caller("Dim b = CsRules.IsLocked(1)", "", "");
    let cases: [(&[(&str, &str)], &str); 4] = [
        (
            &[("Helpers.vb", MODULE), ("Caller.vb", &unqualified)],
            "LogIt()",
        ),
        (
            &[("Helpers.vb", MODULE), ("Caller.vb", &qualified)],
            "LogIt()",
        ),
        (
            &[("Worker.vb", WORKER), ("Caller.vb", &typed_local)],
            "Save()",
        ),
        (
            &[("CsRules.cs", cs), ("Caller.vb", &csharp_static)],
            "IsLocked()",
        ),
    ];
    for (files, callee) in cases {
        let (_d, root) = tmp();
        let r = extract_files(&root, files);
        let by_id = nodes(&r)
            .iter()
            .map(|n| (n["id"].as_str().unwrap().to_string(), n))
            .collect::<BTreeMap<_, _>>();
        let found = call_edges(&r, "Run()", "Caller.vb")
            .into_iter()
            .filter(|e| label(by_id[e["target"].as_str().unwrap()]) == callee)
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "no edge to measure for {callee}");
        assert!(
            ["EXTRACTED", "INFERRED"].contains(&found[0]["confidence"].as_str().unwrap_or("")),
            "{:?}",
            found[0]
        );
    }
}

// P5: a C# call to an overloaded VB Module Sub reaches the overload with
// the call's arity.
#[test]
fn a_csharp_call_to_an_overloaded_vb_module_sub_reaches_the_overload_with_its_arity() {
    let (_d, root) = tmp();
    let module = "Public Module Helpers\n Public Sub LogIt(a As String)\n End Sub\n Public Sub LogIt(a As String, n As Integer)\n End Sub\nEnd Module\n";
    let cs = "public class CsCaller {\n    public void M() { Helpers.LogIt(\"x\"); }\n}\n";
    let r = extract_files(&root, &[("Helpers.vb", module), ("CsCaller.cs", cs)]);
    let edges = call_edges(&r, "M()", "CsCaller.cs");
    assert_eq!(edges.len(), 1, "{edges:?}");
    let target = nodes(&r)
        .iter()
        .find(|n| n["id"] == edges[0]["target"])
        .unwrap();
    assert_eq!(target["metadata"]["arity"], 1);
}

// P7: an unqualified call reaches the method the caller inherits from a
// base class in another file.
#[test]
fn an_unqualified_call_reaches_the_method_inherited_from_a_base_class() {
    let (_d, root) = tmp();
    let base = "Public Class BaseC\n Public Sub LogIt(msg As String)\n End Sub\nEnd Class\n";
    let r = extract_files(
        &root,
        &[
            ("Helpers.vb", MODULE),
            ("BaseC.vb", base),
            (
                "Caller.vb",
                &caller("LogIt(\"x\")", "", " Inherits BaseC\n"),
            ),
        ],
    );
    assert_eq!(
        calls(&r, "Run()", "Caller.vb"),
        BTreeSet::from([pair("LogIt()", "BaseC.vb")])
    );
}

// P8: VB is case-insensitive on the C# side too.
#[test]
fn a_lowercase_vb_call_reaches_a_csharp_static_method() {
    let (_d, root) = tmp();
    let cs = "public static class CsRules {\n    public static bool IsLocked(int id) { return false; }\n}\n";
    let r = extract_files(
        &root,
        &[
            ("CsRules.cs", cs),
            ("Caller.vb", &caller("Dim b = csrules.islocked(1)", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").contains(&pair("IsLocked()", "CsRules.cs")));
}

// H15: `Helpers` declared by two Modules in two namespaces the caller does
// not import: the name is not declared, so no edge.
#[test]
fn a_module_name_declared_in_two_unimported_namespaces_binds_to_neither() {
    let (_d, root) = tmp();
    let first = format!("Namespace NsA\n{MODULE}End Namespace\n");
    let second = format!("Namespace NsB\n{MODULE}End Namespace\n");
    let r = extract_files(
        &root,
        &[
            ("HelpersA.vb", &first),
            ("HelpersB.vb", &second),
            ("Caller.vb", &caller("Helpers.LogIt(\"x\")", "", "")),
        ],
    );
    assert!(calls(&r, "Run()", "Caller.vb").is_empty());
}

// H16 (#2406): rebuilding only the changed caller still binds its call into
// the unchanged Module file.
#[test]
fn an_incremental_rebuild_of_only_the_caller_keeps_its_call_into_an_unchanged_module() {
    let (_d, root) = tmp();
    let corpus = root.join("corpus");
    fs::create_dir_all(&corpus).unwrap();
    fs::write(corpus.join("Helpers.vb"), MODULE).unwrap();
    let caller_path = corpus.join("Caller.vb");
    fs::write(&caller_path, caller("LogIt(\"x\")", "", "")).unwrap();
    let full = watch::rebuild(
        &corpus,
        &RebuildOptions {
            no_cluster: true,
            acquire_lock: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(full.success, "{:?}", full.messages);
    fs::write(
        &caller_path,
        caller("LogIt(\"x\")", " Public Sub Other()\n End Sub\n", ""),
    )
    .unwrap();
    let partial = watch::rebuild(
        &corpus,
        &RebuildOptions {
            incremental: true,
            changed_paths: Some(vec![caller_path.clone()]),
            no_cluster: true,
            acquire_lock: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(partial.success, "{:?}", partial.messages);
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(corpus.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let by_id = nodes(&graph)
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    let called = edges(&graph)
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && by_id[e["source"].as_str().unwrap()]["label"] == "Run()"
        })
        .map(|e| {
            let target = by_id[e["target"].as_str().unwrap()];
            (
                target["label"].as_str().unwrap_or("").to_string(),
                target["source_file"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect::<BTreeSet<_>>();
    assert!(
        called.contains(&pair("LogIt()", "Helpers.vb")),
        "{called:?}"
    );
}

// H17: a class whose base leaves the corpus (a Form, a Page) may inherit a
// member of that name: the Module call is made, as INFERRED with that
// reason.
#[test]
fn a_call_from_a_class_with_an_external_base_reaches_the_module_as_inferred() {
    for call in ["LogIt(\"x\")", "Helpers.LogIt(\"x\")"] {
        let (_d, root) = tmp();
        let r = extract_files(
            &root,
            &[
                ("Helpers.vb", MODULE),
                (
                    "Caller.vb",
                    &caller(call, "", " Inherits System.Windows.Forms.Form\n"),
                ),
            ],
        );
        let edges = call_edges(&r, "Run()", "Caller.vb");
        assert_eq!(edges.len(), 1, "{call}: {edges:?}");
        assert_eq!(
            edges[0]["target"],
            node_id(&r, "LogIt()", "Helpers.vb").as_str()
        );
        assert_eq!(edges[0]["confidence"], "INFERRED");
        assert_eq!(edges[0]["confidence_score"], 0.85);
        assert_eq!(edges[0]["context"], "external_base_may_hide");
    }
}

// H18: `.Save()` inside `With w` calls w's Save, not the caller's own.
#[test]
fn a_member_call_inside_a_with_block_is_not_a_call_on_the_callers_own_type() {
    let (_d, root) = tmp();
    let own = " Public Sub Save()\n End Sub\n";
    let body = "Dim w As New Worker()\n  With w\n   .Save()\n  End With";
    let r = extract_files(
        &root,
        &[("Worker.vb", WORKER), ("Caller.vb", &caller(body, own, ""))],
    );
    assert!(!calls(&r, "Run()", "Caller.vb").contains(&pair("Save()", "Caller.vb")));
}

// H19: a local delegate hides a method of the same name.
#[test]
fn a_call_of_a_local_delegate_is_not_a_call_of_a_same_named_method() {
    let (_d, root) = tmp();
    let own = " Public Sub handler(x As Integer)\n End Sub\n";
    let body =
        "Dim handler As Action(Of Integer) = Sub(i As Integer) Console.WriteLine(i)\n  handler(1)";
    let r = extract_files(&root, &[("Caller.vb", &caller(body, own, ""))]);
    assert!(calls(&r, "Run()", "Caller.vb").is_empty());
}

// H20: a property, field or delegate field named like the Module's Sub
// hides it.
#[test]
fn a_property_or_field_named_like_a_module_sub_hides_it() {
    for member in [
        " Public Property LogIt As String\n",
        " Private LogIt As String\n",
        " Private LogIt As Action(Of String)\n",
    ] {
        let (_d, root) = tmp();
        let r = extract_files(
            &root,
            &[
                ("Helpers.vb", MODULE),
                ("Caller.vb", &caller("LogIt(\"x\")", member, "")),
            ],
        );
        assert!(
            !calls(&r, "Run()", "Caller.vb").contains(&pair("LogIt()", "Helpers.vb")),
            "{member}"
        );
    }
}

const CS_RULES: &str = "namespace Acme.Rules {\n    public static class NsRules { public static bool Check(int x) { return x > 0; } }\n    public class Inst { public void Run() { } }\n}\n";

// #4570 review: an INFERRED VB -> C# call survives the cross-language
// phantom filter.
#[test]
fn an_inferred_vb_call_into_csharp_is_kept_in_the_built_graph() {
    for (body, inherits, callee) in [
        (
            "Acme.Rules.NsRules.Check(1)",
            " Inherits System.Windows.Forms.Form\n",
            "Check()",
        ),
        ("Dim r As New Acme.Rules.Inst()\n  r.Run()", "", "Run()"),
    ] {
        let (_d, root) = tmp();
        let r = extract_files(
            &root,
            &[
                ("NsRules.cs", CS_RULES),
                ("Caller.vb", &caller(body, "", inherits)),
            ],
        );
        let built = graph_calls(&r, "Run()", "Caller.vb", &root);
        // Upstream reads the built labels `NsRules.Check()` / `Inst.Run()`;
        // the owner prefix the build adds is not what is tested here.
        assert!(
            built
                .iter()
                .any(|(label, file)| file == "NsRules.cs" && label.ends_with(callee)),
            "{callee}: {built:?}"
        );
    }
}

// #4570 review: C# cannot call a VB Module member by its bare name; the
// shared name pass still matches it, and the filter still drops that edge.
#[test]
fn a_csharp_bare_name_never_reaches_a_vb_module_member_in_the_built_graph() {
    let (_d, root) = tmp();
    let cs = "public class CsCaller {\n    public void P_CsBare() { LogIt(\"x\"); }\n}\n";
    let r = extract_files(&root, &[("Helpers.vb", MODULE), ("CsCaller.cs", cs)]);
    let built = graph_calls(&r, "P_CsBare()", "CsCaller.cs", &root);
    assert!(
        !built
            .iter()
            .any(|(label, file)| file == "Helpers.vb" && label.ends_with("LogIt()")),
        "{built:?}"
    );
}
