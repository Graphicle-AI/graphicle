// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_conditional_initializers.py
//! Bounded static branch views recover C++ expression directives without
//! cpp (Graphify 0.9.106: c848ea2a, 81ade8f8, abb21588, 53cc9278).
//!
//! The upstream checks that watch `_extract_generic` through a monkeypatch
//! (how many views were parsed, and their bytes) are unit tests of
//! `extractors::cpp_conditional`; the spliced-directive scans of
//! `_cpp_conditional_groups` are unit tests there too.
use graphicle::extract::{ExtractOptions, extract};
use graphicle::extract_languages::extract_language;
use graphicle::extractors::cpp_conditional::stamp_condition_provenance;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// `_extract`: `extract_cpp` on `conditional.cpp`.
fn extract_cpp(source: &[u8]) -> Value {
    let (_dir, root) = tmp();
    let path = root.join("conditional.cpp");
    fs::write(&path, source).unwrap();
    extract_language(&path, "CPP")
}

fn coverage(result: &Value) -> &Value {
    &result["nodes"][0]["metadata"]["cpp_conditional_recovery"]
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

fn label_location<'v>(result: &'v Value, label: &str) -> &'v Value {
    &result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label)
        .unwrap()["source_location"]
}

fn raw_calls(result: &Value) -> BTreeMap<String, Value> {
    result["raw_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["callee"].as_str().unwrap().to_string(), c.clone()))
        .collect()
}

fn options(root: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.to_path_buf()),
        parallel: false,
        ..Default::default()
    }
}

fn calls_of(result: &Value) -> Vec<Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .cloned()
        .collect()
}

#[test]
fn initializer_recovery_preserves_bytes_and_locations() {
    let source = "// \u{e9} byte offsets\r\nnamespace Demo {\r\nint values[] = {\r\n1,\r\n\
                  #ifndef NDEBUG\r\n2,\r\n#endif\r\n3\r\n};\r\nvoid After() {}\r\n}\r\n"
        .as_bytes();
    let result = extract_cpp(source);
    assert!(!truthy(&result["parse_errors"]));
    assert_eq!(label_location(&result, "After()"), "L10");
    let recovery = coverage(&result);
    assert_eq!(recovery["status"], "recovered");
    // The original parse plus the present and absent branch views.
    assert_eq!(recovery["variant_count"], 2);
    assert!(truthy(&recovery["recovered_from"]["first_error_line"]));
    assert_eq!(recovery["conditions_evaluated"], false);
    assert_eq!(recovery["combinations_enumerated"], false);
    let group = &recovery["groups"][0];
    assert_eq!(group["line"], 5);
    let branch = &group["branches"][0];
    let (start, end) = (
        branch["start_byte"].as_u64().unwrap() as usize,
        branch["end_byte"].as_u64().unwrap() as usize,
    );
    assert_eq!(&source[start..end], b"\r\n2,\r\n");
    assert_eq!(branch["start_line"], 6);
    assert_eq!(branch["end_line"], 6);
}

#[test]
fn alternatives_are_parsed_separately_and_keep_call_provenance() {
    let result = extract_cpp(
        b"int First(); int Second(); void Run() {
int values[] = {
#if FEATURE
First()
#else
Second()
#endif
};
}
void After() {}
",
    );
    assert!(!truthy(&result["parse_errors"]));
    let calls = raw_calls(&result);
    assert!(calls.contains_key("First") && calls.contains_key("Second"));
    assert_eq!(calls["First"]["source_location"], "L4");
    assert_eq!(calls["Second"]["source_location"], "L6");
    assert_eq!(
        calls["First"]["metadata"]["cpp_conditions"],
        json!([{"group_line": 3, "branch": 0}])
    );
    assert_eq!(
        calls["Second"]["metadata"]["cpp_conditions"],
        json!([{"group_line": 3, "branch": 1}])
    );
    // Flattening these alternatives would produce invalid `First() Second()`.
    assert_eq!(coverage(&result)["variant_count"], 2);
}

#[test]
fn valid_cpp_keeps_existing_call_pair_deduplication() {
    let result = extract_cpp(b"void First() {}\nvoid Run() {\nFirst();\nFirst();\n}\n");
    let calls = calls_of(&result);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["source_location"], "L3");
}

fn repeated_conditional_calls(group_count: usize) {
    let mut lines = vec![
        "int First() { return 1; }".to_string(),
        "int Second() { return 2; }".into(),
        "void Run() {".into(),
    ];
    let mut expected = BTreeSet::new();
    for index in 0..group_count {
        let group_line = lines.len() as i64 + 2;
        lines.extend([
            format!("int values_{index}[] = {{"),
            format!("#if FEATURE_{index}"),
            "First()".into(),
            "#else".into(),
            "Second()".into(),
            "#endif".into(),
            "};".into(),
        ]);
        expected.insert((
            "First()".to_string(),
            format!("L{}", group_line + 1),
            group_line,
            0,
        ));
        expected.insert((
            "Second()".to_string(),
            format!("L{}", group_line + 3),
            group_line,
            1,
        ));
    }
    lines.extend(["}".into(), "void After() {}".into()]);
    let (_dir, root) = tmp();
    let path = root.join("conditional.cpp");
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let results = (0..2)
        .map(|_| extract(std::slice::from_ref(&path), &options(&root)).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results[0], results[1]);
    for result in &results {
        let mut labels = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["label"].as_str().unwrap())
            .collect::<Vec<_>>();
        labels.sort();
        assert_eq!(
            labels,
            ["After()", "First()", "Run()", "Second()", "conditional.cpp"]
        );
        let nodes = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap(), n))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(nodes.len(), 5);
        let recovery = &nodes
            .values()
            .find(|n| n["label"] == "conditional.cpp")
            .unwrap()["metadata"]["cpp_conditional_recovery"];
        assert_eq!(recovery["status"], "recovered");
        assert_eq!(recovery["variant_count"], group_count + 1);
        let calls = calls_of(result);
        assert_eq!(calls.len(), 2 * group_count);
        let label = |id: &Value| nodes[id.as_str().unwrap()]["label"].as_str().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|e| label(&e["source"]))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["Run()"])
        );
        let found = calls
            .iter()
            .map(|e| {
                let condition = &e["metadata"]["cpp_conditions"][0];
                (
                    label(&e["target"]).to_string(),
                    e["source_location"].as_str().unwrap().to_string(),
                    condition["group_line"].as_i64().unwrap(),
                    condition["branch"].as_i64().unwrap(),
                )
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(found, expected);
        assert!(
            calls
                .iter()
                .all(|e| e["metadata"]["cpp_conditions"].as_array().unwrap().len() == 1)
        );
    }
}

#[test]
fn repeated_conditional_calls_preserve_each_site_without_adding_symbols_3() {
    repeated_conditional_calls(3);
}

#[test]
fn repeated_conditional_calls_preserve_each_site_without_adding_symbols_8() {
    repeated_conditional_calls(8);
}

#[test]
fn nested_conditionals_cover_each_branch_with_ancestor_provenance() {
    let result = extract_cpp(
        b"int One(); int Two(); int Three(); void Run() {
int values[] = {
#if OUTER
#if INNER
One(),
#else
Two(),
#endif
#else
Three(),
#endif
0};
}
",
    );
    assert!(!truthy(&result["parse_errors"]));
    let calls = raw_calls(&result);
    for name in ["One", "Two", "Three"] {
        assert!(calls.contains_key(name), "{name}");
    }
    assert_eq!(
        calls["Two"]["metadata"]["cpp_conditions"],
        json!([{"group_line": 3, "branch": 0}, {"group_line": 4, "branch": 1}])
    );
    assert_eq!(
        calls["Three"]["metadata"]["cpp_conditions"],
        json!([{"group_line": 3, "branch": 1}])
    );
    assert_eq!(coverage(&result)["variant_count"], 3);
}

#[test]
fn argument_conditionals_recover_calls_without_flattening() {
    let result = extract_cpp(
        b"int First(); int Second(); void Consume(int);
void Run() { Consume(
#if FEATURE
First()
#else
Second()
#endif
); }
",
    );
    assert!(!truthy(&result["parse_errors"]));
    let calls = raw_calls(&result);
    for name in ["Consume", "First", "Second"] {
        assert!(calls.contains_key(name), "{name}");
    }
    assert_eq!(coverage(&result)["status"], "recovered");
}

#[test]
fn comments_strings_and_raw_strings_do_not_create_directives() {
    let result = extract_cpp(
        br#"const char* raw = u8R"tag(
#if RAW_STRING
#else
)tag";
/*
#ifndef COMMENT
#endif
*/
const char* escaped = "continued\
#if STRING";
const char character = '#'; // #ifdef LINE_COMMENT
int values[] = {
#ifndef REAL
1,
#endif
0};
"#,
    );
    assert!(!truthy(&result["parse_errors"]));
    let groups = coverage(&result)["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["branches"][0]["directive"], "#ifndef REAL");
}

#[test]
fn malformed_conditionals_retain_original_parse_errors() {
    for directives in [
        "#if FLAG\n1,\n", // Missing endif.
        "#if FLAG\n1,\n#else\n2,\n#else\n3,\n#endif\n",
        "#if FLAG\n1,\n#else\n2,\n#elif OTHER\n3,\n#endif\n",
        "#ifdef FLAG EXTRA\n1,\n#endif\n",
        "#if FLAG\n1,\n#endif EXTRA\n",
        "#if )\n1,\n#endif\n",
        "#if FLAG &&\n1,\n#endif\n",
        "#if defined(\n1,\n#endif\n",
    ] {
        let source = format!("int values[] = {{\n{directives}0}};\n");
        let result = extract_cpp(source.as_bytes());
        assert!(truthy(&result["parse_errors"]), "{directives:?}");
        assert_eq!(coverage(&result)["status"], "unrecovered", "{directives:?}");
        assert_eq!(
            coverage(&result)["recovered_from"],
            result["parse_errors"],
            "{directives:?}"
        );
    }
}

#[test]
fn unrelated_syntax_errors_are_not_hidden() {
    let result = extract_cpp(
        b"int values[] = {
#if FLAG
1,
#endif
0};
void Broken( {
",
    );
    assert!(truthy(&result["parse_errors"]));
    assert_eq!(coverage(&result)["status"], "unrecovered");
    assert_eq!(
        coverage(&result)["reason"],
        "a branch view still has parse errors"
    );
}

/// Upstream lowered `_CPP_CONDITIONAL_VARIANT_LIMIT` to 2; the fixed limit
/// of 32 views is reached here with 32 one-branch groups (33 views), and
/// the limit is checked before any view is parsed.
#[test]
fn branch_view_limit_fails_before_trying_variants() {
    let source = format!(
        "int values[] = {{\n{}0}};\n",
        (0..32)
            .map(|i| format!("#if FLAG_{i}\n{i},\n#endif\n"))
            .collect::<String>()
    );
    let result = extract_cpp(source.as_bytes());
    assert!(truthy(&result["parse_errors"]));
    assert_eq!(coverage(&result)["reason"], "branch-view limit exceeded");
}

/// `test_rejected_recovery_preserves_the_entire_original_result`: the
/// original parse is rebuilt with the generic extractor and compared whole.
#[test]
fn rejected_recovery_preserves_the_entire_original_result() {
    let cases = [
        (
            "int values[] {
#if FLAG
[]{ struct Local {}; return 1; }(),
#else
[]{ struct Local {}; return 2; }(),
#endif
0};
"
            .to_string(),
            "branch views have conflicting symbol identities",
        ),
        (
            format!(
                "int values[] {{\n{}0}};\n",
                "#if FLAG\n1,\n#endif\n".repeat(129)
            ),
            "conditional-group limit exceeded",
        ),
    ];
    let config = graphicle::extractors::engine_config::config("CPP").unwrap();
    for (source, reason) in cases {
        let (_dir, root) = tmp();
        let path = root.join("conditional.cpp");
        fs::write(&path, &source).unwrap();
        let result = extract_language(&path, "CPP");
        let coverage = coverage(&result).clone();
        assert_eq!(coverage["status"], "unrecovered", "{reason}");
        assert_eq!(coverage["reason"], reason);
        let mut expected =
            graphicle::extractors::engine::extract_generic(&path, &config, Some(source.as_bytes()));
        assert_eq!(result["parse_errors"], expected["parse_errors"]);
        let file = &mut expected["nodes"][0];
        if !file["metadata"].is_object() {
            file["metadata"] = json!({});
        }
        file["metadata"]["cpp_conditional_recovery"] = coverage;
        assert_eq!(result, expected, "{reason}");
    }
}

/// Upstream patched `Path.read_bytes` and `subprocess.run`; here the
/// include targets hold a sentinel that must not reach the result.
#[test]
fn include_paths_are_never_opened_and_no_preprocessor_runs() {
    let (_dir, root) = tmp();
    let secret = root.join("secret.hpp");
    fs::write(&secret, "HOST_SECRET_SENTINEL").unwrap();
    let path = root.join("conditional.cpp");
    let source = format!(
        "#include \"{}\"\n#include \"../secret.hpp\"\n\
         int values[] = {{\n#if FLAG\n1,\n#endif\n0}};\n",
        secret.to_string_lossy().replace('\\', "/")
    );
    fs::write(&path, source).unwrap();
    let result = extract_language(&path, "CPP");
    assert!(!truthy(&result["parse_errors"]));
    assert_eq!(coverage(&result)["status"], "recovered");
    assert!(!result.to_string().contains("HOST_SECRET_SENTINEL"));
}

#[test]
fn valid_nonexpression_conditionals_keep_existing_extraction() {
    let result = extract_cpp(
        b"#ifdef FLAG
void First() {}
#else
void Second() {}
#endif
",
    );
    assert!(!truthy(&result["parse_errors"]));
    let labels = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["label"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert!(labels.contains("First()") && labels.contains("Second()"));
    assert!(!truthy(coverage(&result)));
}

#[test]
fn digit_separators_do_not_open_character_literals() {
    let result = extract_cpp(
        b"int values[] = {1'000, 0xAB'CD, 0x1.A'Bp0,
#if FLAG
2,
#endif
3};
char later = 'x';
void After() {}
",
    );
    assert!(!truthy(&result["parse_errors"]));
    assert_eq!(
        coverage(&result)["groups"][0]["branches"][0]["directive"],
        "#if FLAG"
    );
    assert_eq!(label_location(&result, "After()"), "L7");
}

#[test]
fn spliced_line_comments_hide_directive_looking_lines() {
    let result = extract_cpp(
        b"int values[] = {\n// continued comment \\\n#if PHANTOM\n1,\n\
          // another continued comment \\\n#endif\n#ifndef REAL\n2,\n#endif\n0};\n",
    );
    assert!(!truthy(&result["parse_errors"]));
    assert_eq!(coverage(&result)["groups"].as_array().unwrap().len(), 1);
}

#[test]
fn spliced_non_directive_line_is_not_recovered() {
    let result = extract_cpp(b"int values[] = { \\\n#if PHANTOM\n1};\n");
    assert!(truthy(&result["parse_errors"]));
    assert!(!truthy(coverage(&result)));
}

#[test]
fn multiline_directive_preserves_original_body_offsets() {
    let source =
        b"int values[] = {\r\n#if defined(ONE) && \\\r\n defined(TWO)\r\n2,\r\n#endif\r\n0};\r\n";
    let result = extract_cpp(source);
    assert!(!truthy(&result["parse_errors"]));
    let branch = &coverage(&result)["groups"][0]["branches"][0];
    assert_eq!(
        branch["directive"],
        "#if defined(ONE) && \\\r\n defined(TWO)"
    );
    let (start, end) = (
        branch["start_byte"].as_u64().unwrap() as usize,
        branch["end_byte"].as_u64().unwrap() as usize,
    );
    assert_eq!(&source[start..end], b"\r\n2,\r\n");
    assert_eq!(branch["start_line"], 4);
    assert_eq!(branch["end_line"], 4);
}

#[test]
fn split_member_names_without_precise_guard_provenance_fail_closed() {
    let body = "struct Worker { int First(){return 1;} int Second(){return 2;} };
void Consume(int);
void Run(Worker& w) { Consume(w.
#if FLAG
First
#else
Second
#endif
()); }
";
    for outer in [false, true] {
        let source = if outer {
            format!("#ifdef OUTER\n{body}#endif\n")
        } else {
            body.to_string()
        };
        let result = extract_cpp(source.as_bytes());
        assert!(truthy(&result["parse_errors"]), "outer={outer}");
        assert_eq!(coverage(&result)["status"], "unrecovered", "outer={outer}");
        assert_eq!(
            coverage(&result)["reason"],
            "branch-spanning records lack source guard provenance",
            "outer={outer}"
        );
    }
}

fn later_resolver_edges(warm: bool, expression: &str) {
    let (_dir, root) = tmp();
    let header = root.join("worker.hpp");
    fs::write(
        &header,
        "int Fetch() { return 1; }\n\
         struct Worker { template<class T> int Tick() { return 1; } };",
    )
    .unwrap();
    let caller = root.join("use.cpp");
    fs::write(
        &caller,
        format!(
            "#include \"worker.hpp\"\nvoid Run(Worker& w) {{ int values[] = {{\n\
             #if FEATURE\n{expression},\n#else\n0,\n#endif\n}}; }}\n"
        ),
    )
    .unwrap();
    let mut result = extract(&[header.clone(), caller.clone()], &options(&root)).unwrap();
    let cold = calls_of(&result);
    if warm {
        result = extract(&[caller.clone(), header.clone()], &options(&root)).unwrap();
    }
    let calls = calls_of(&result);
    let case = format!("warm={warm} {expression}");
    assert_eq!(calls, cold, "{case}");
    assert_eq!(calls.len(), 1, "{case}");
    assert_eq!(
        calls[0]["metadata"]["cpp_conditions"],
        json!([{"group_line": 3, "branch": 0}]),
        "{case}"
    );
    assert_eq!(calls[0]["source_file"], "use.cpp", "{case}");
    assert_eq!(calls[0]["source_location"], "L4", "{case}");
    if !warm {
        let other = |key: &str| {
            result[key]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["source_file"] != "use.cpp")
                .cloned()
                .collect::<Vec<_>>()
        };
        let fresh = extract(
            std::slice::from_ref(&caller),
            &ExtractOptions {
                resolution_context_nodes: other("nodes"),
                resolution_context_edges: other("edges"),
                ..options(&root)
            },
        )
        .unwrap();
        assert_eq!(calls_of(&fresh), calls, "{case}");
    }
}

#[test]
fn later_resolver_edges_keep_the_callsite_conditions() {
    for warm in [false, true] {
        for expression in ["w.Tick<int>()", "Fetch()"] {
            later_resolver_edges(warm, expression);
        }
    }
}

#[test]
fn unrecovered_or_malformed_cached_ranges_cannot_add_conditions() {
    for coverage in [
        json!({"status": "unrecovered",
               "groups": [{"line": 1, "branches": [{"start_line": 2, "end_line": 4}]}]}),
        json!({"status": "recovered", "groups": null}),
        json!({"status": "recovered", "groups": [{"line": 1,
               "branches": [null, {"start_line": "2", "end_line": 4}]}]}),
    ] {
        let mut nodes = vec![json!({"source_file": "use.cpp",
            "metadata": {"cpp_conditional_recovery": coverage}})];
        let mut edges = vec![json!({"source_file": "use.cpp", "source_location": "L3"})];
        stamp_condition_provenance(&mut nodes, &mut edges);
        assert!(edges[0].get("metadata").is_none(), "{coverage}");
    }
}
