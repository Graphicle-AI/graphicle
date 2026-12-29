use graphicle_memory::{
    ABI, MAX_REQUEST_BYTES, cache, dispatch,
    graph::{
        Graph, GraphHandle,
        cross_repo_imports::{PackageManifest, link, sources_below},
        registry,
        retrieval::{forget_index, resident_index},
    },
    graphicle_call, graphicle_free, packing,
    stem::Stemmer,
    structure::{Limits, analyze, analyze_with},
};
use serde_json::{Value, json};
use std::sync::{Arc, Barrier};

#[test]
fn deeply_nested_patterns_and_assignments_do_not_overflow_stack() {
    // Run on a compact 2 MiB stack (matching default macOS spawn_blocking threads)
    // to prove iterative pattern_names / assignment_names cannot stack-overflow.
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            for depth in [5_000, 35_000] {
                let js_pattern = format!("let {}x{} = 1;\n", "[".repeat(depth), "]".repeat(depth));
                let js_res = analyze("deep_pattern.js", &js_pattern).unwrap();
                assert!(js_res["symbols"].is_array());
                if depth > 32_768 {
                    assert_eq!(js_res["complete"], false);
                    assert!(
                        js_res["issues"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|v| v.as_str() == Some("Pattern nesting limit reached")),
                        "expected pattern nesting limit issue: {js_res}"
                    );
                }

                let py_chain = format!("a{} = 1\n", ".b".repeat(depth));
                let py_res = analyze("deep_assign.py", &py_chain).unwrap();
                assert!(py_res["symbols"].is_array());
                if depth > 32_768 {
                    assert_eq!(py_res["complete"], false);
                }

                let rs_tuple = format!(
                    "fn f() {{ let {}x{} = 1; }}\n",
                    "(".repeat(depth),
                    ")".repeat(depth)
                );
                let rs_res = analyze("deep_tuple.rs", &rs_tuple).unwrap();
                assert!(rs_res["symbols"].is_array());
            }
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn analyze_with_bounds_nested_scope_memory_and_shadowed_bindings() {
    let long_name = "a".repeat(2_048);
    let mut nested = String::new();
    for i in 0..80 {
        nested.push_str(&format!("function f_{i}_{long_name}() {{\n"));
    }
    for i in 0..500 {
        nested.push_str(&format!("let v_{i} = 1;\n"));
    }
    for _ in 0..80 {
        nested.push_str("}\n");
    }

    let limits = Limits {
        bytes: 4 * 1024 * 1024,
        calls: 1_000,
        symbols: 50,
        nodes: 500_000,
    };
    let analysis = analyze_with("nested_amp.js", &nested, &limits).unwrap();
    assert!(analysis["symbols"].as_array().unwrap().len() <= 50);
    assert!(analysis["shadowed_bindings"].as_array().unwrap().len() <= 50);
    assert_eq!(analysis["limited"], "symbols");
    assert_eq!(analysis["complete"], false);

    // Identifiers exceeding MAX_IDENT_BYTES (512) are not retained in symbols or shadowed_bindings.
    let huge_ident = "z".repeat(1_024);
    let small_src = format!("function {huge_ident}() {{\n  let {huge_ident} = 1;\n}}\n");
    let small_res = analyze("huge_ident.js", &small_src).unwrap();
    assert!(small_res["symbols"].as_array().unwrap().is_empty());
    assert!(
        small_res["shadowed_bindings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn expanded_sweep_line_matches_innermost_callers_for_many_symbols_and_calls() {
    let mut go = String::from("package main\n\n");
    for i in 0..400 {
        go.push_str(&format!("func f{i}() {{}}\n"));
    }
    go.push_str("func driver() {\n");
    for _ in 0..2_000 {
        go.push_str("\twork()\n");
    }
    go.push_str("}\n");

    let analysis = analyze("many.go", &go).unwrap();
    let calls = analysis["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2_000);
    for call in calls {
        assert_eq!(call["caller"], "driver");
        assert_eq!(call["callee"], "work");
    }
}

#[test]
fn packing_focus_span_handles_paragraph_dense_inputs_within_budget() {
    let body = format!(
        "Header date: 2026-01-01\n\n{}user: The secret codeword is amethyst.\n",
        "\n\n".repeat(1_200)
    );
    let body_wordy = format!(
        "Header date: 2026-01-01\n\n{}user: The secret codeword is sapphire.\n",
        "filler paragraph word.\n\n".repeat(300)
    );
    let hit_blank = json!({
        "identity": "h_blank",
        "text": body,
        "source": {
            "id": "file:blank.txt",
            "path": "blank.txt",
            "source_kind": "repository_file",
            "byte_start": 0,
            "byte_end": body.len(),
            "line": 1,
            "sha256": "h1"
        }
    });
    let hit_wordy = json!({
        "identity": "h_wordy",
        "text": body_wordy,
        "source": {
            "id": "file:wordy.txt",
            "path": "wordy.txt",
            "source_kind": "repository_file",
            "byte_start": 0,
            "byte_end": body_wordy.len(),
            "line": 1,
            "sha256": "h2"
        }
    });

    let next_paths: Vec<String> = (0..40).map(|i| format!("src/next_{i}.rs")).collect();
    let request = json!({
        "repo": {"id": "r1", "name": "Repo", "snapshot": "s1"},
        "question": "What is the secret codeword amethyst sapphire?",
        "hits": [hit_blank, hit_wordy],
        "memories": [],
        "max_tokens": 512,
        "max_chars": 2500,
        "pack_focus": true,
        "next_files": {"paths": next_paths, "limit": 20}
    });
    let packed = packing::pack(&request).unwrap();
    let md = packed["markdown"].as_str().unwrap();
    assert!(md.contains("amethyst"), "focused paragraph missing: {md}");
    assert!(packed["tokens"].as_u64().unwrap() <= 512);
    assert!(packed["characters"].as_u64().unwrap() <= 2500);
}

#[test]
fn packing_focus_span_segments_non_ascii_utf8_and_blank_paragraphs() {
    let cjk_body = format!(
        "{}日本語段落\n\nneedle_cjk\n\n{}",
        "日本語\n\n".repeat(500),
        "ééé\n\n".repeat(300)
    );
    let blank_body = format!(
        "Header\n\n{}needle_blank\n\n{}",
        "\n\n".repeat(500),
        "\t\t\n\n".repeat(500)
    );
    let hit_cjk = json!({
        "identity": "h_cjk",
        "text": cjk_body,
        "source": {
            "id": "file:cjk.txt",
            "path": "cjk.txt",
            "source_kind": "repository_file",
            "byte_start": 0,
            "byte_end": cjk_body.len(),
            "line": 1,
            "sha256": "cjk"
        }
    });
    let hit_blank = json!({
        "identity": "h_blank2",
        "text": blank_body,
        "source": {
            "id": "file:blank2.txt",
            "path": "blank2.txt",
            "source_kind": "repository_file",
            "byte_start": 0,
            "byte_end": blank_body.len(),
            "line": 1,
            "sha256": "blank2"
        }
    });

    let request = json!({
        "repo": {"id": "r1", "name": "Repo", "snapshot": "s1"},
        "question": "Find needle_cjk and needle_blank",
        "hits": [hit_cjk, hit_blank],
        "memories": [],
        "max_tokens": 800,
        "max_chars": 2400,
        "pack_focus": true
    });
    let packed = packing::pack(&request).unwrap();
    let md = packed["markdown"].as_str().unwrap();
    assert!(md.contains("needle_cjk"), "missing focused CJK hit: {md}");
    assert!(
        md.contains("needle_blank"),
        "missing focused blank hit: {md}"
    );
    assert!(packed["tokens"].as_u64().unwrap() <= 800);
    assert!(packed["characters"].as_u64().unwrap() <= 2400);
}

#[test]
fn sharded_cache_shares_plain_features_across_stemmed_misses_and_parallel_threads() {
    let scope = "m1-sharded-cache-test";
    cache::clear(scope).unwrap();

    let text = "Running runners ran swiftly across cached shards.";
    let mut stemmer = Stemmer::default();
    let stemmed = cache::stemmed_features(scope, text, &mut stemmer).unwrap();
    assert_eq!(stemmed.words.get("run"), 1);

    // The plain entry populated during the stemmed_features miss must be reused.
    let before_misses = cache::stats().unwrap()["misses"].as_u64().unwrap();
    let plain = cache::features(scope, text).unwrap();
    let after_misses = cache::stats().unwrap()["misses"].as_u64().unwrap();
    assert_eq!(before_misses, after_misses);
    assert_eq!(plain.length, stemmed.length);

    let barrier = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|tid| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let mut local_stemmer = Stemmer::default();
                for i in 0..32 {
                    let item = format!("parallel passage {i} from thread {}", tid % 2);
                    let f = cache::features(scope, &item).unwrap();
                    let s = cache::stemmed_features(scope, &item, &mut local_stemmer).unwrap();
                    assert_eq!(f.length, s.length);
                    let spans = cache::layout(scope, &format!("sha-{i}"), 128, 32, || {
                        Ok(vec![cache::Span {
                            start: 0,
                            end: 4,
                            line: 1,
                            end_line: 1,
                        }])
                    })
                    .unwrap();
                    assert_eq!(spans.len(), 1);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    cache::clear(scope).unwrap();
}

#[test]
fn resident_index_single_flights_same_graph_and_runs_concurrent_graphs() {
    let make_graph = |name: &str| {
        Graph::from_node_link(
            &json!({
                "directed": true,
                "multigraph": false,
                "graph": {},
                "nodes": [
                    {"id": "n1", "label": format!("{name}_fn()"), "source_file": "src/lib.rs"}
                ],
                "links": []
            }),
            "links",
        )
        .unwrap()
    };

    let info_a = registry().open(GraphHandle::new(make_graph("alpha")), Some("m1-res-a"));
    let info_b = registry().open(GraphHandle::new(make_graph("beta")), Some("m1-res-b"));
    let handle_a = registry().get(&info_a.graph_ref).unwrap();
    let handle_b = registry().get(&info_b.graph_ref).unwrap();

    let barrier = Arc::new(Barrier::new(4));
    let mut threads = Vec::new();
    for idx in 0..4 {
        let barrier = Arc::clone(&barrier);
        let h_a = handle_a.clone();
        let h_b = handle_b.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            if idx % 2 == 0 {
                (0, resident_index("m1-res-a", &h_a))
            } else {
                (1, resident_index("m1-res-b", &h_b))
            }
        }));
    }
    let mut a_indexes = Vec::new();
    let mut b_indexes = Vec::new();
    for t in threads {
        let (kind, idx) = t.join().unwrap();
        if kind == 0 {
            a_indexes.push(idx);
        } else {
            b_indexes.push(idx);
        }
    }
    assert!(Arc::ptr_eq(&a_indexes[0], &a_indexes[1]));
    assert!(Arc::ptr_eq(&b_indexes[0], &b_indexes[1]));

    assert!(registry().close("m1-res-a"));
    assert!(registry().close("m1-res-b"));
    forget_index("m1-res-a");
    forget_index("m1-res-b");
}

#[test]
fn graphicle_call_c_ffi_roundtrips_and_rejects_invalid_inputs() {
    let mut out_len = 999usize;
    let null_out = unsafe { graphicle_call(b"{}".as_ptr(), 2, std::ptr::null_mut()) };
    assert!(null_out.is_null());

    let null_in = unsafe { graphicle_call(std::ptr::null(), 10, &mut out_len) };
    assert!(null_in.is_null());
    assert_eq!(out_len, 0);

    out_len = 999;
    let too_big = unsafe { graphicle_call(b"{}".as_ptr(), MAX_REQUEST_BYTES + 1, &mut out_len) };
    assert!(too_big.is_null());
    assert_eq!(out_len, 0);

    let req = json!({"abi": ABI, "operation": "info"}).to_string();
    let ptr = unsafe { graphicle_call(req.as_ptr(), req.len(), &mut out_len) };
    assert!(!ptr.is_null());
    assert!(out_len > 0);
    let response_slice = unsafe { std::slice::from_raw_parts(ptr, out_len) };
    let parsed: Value = serde_json::from_slice(response_slice).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["result"]["abi"], ABI);
    unsafe { graphicle_free(ptr, out_len) };

    // Sanity check normal dispatch remains intact.
    assert!(dispatch(json!({"operation": "info"})).is_ok());
}

#[test]
fn cross_repo_imports_handles_malformed_js_braces_and_confined_sources() {
    let importer = Graph::from_node_link(
        &json!({
            "directed": true,
            "multigraph": false,
            "graph": {},
            "nodes": [
                {"id": "app_js", "label": "app.js", "source_file": "src/app.js"},
                {"id": "ref_pkg", "label": "pkg", "file_type": "concept", "type": "external", "external": true, "source_file": ""}
            ],
            "links": [
                {"source": "app_js", "target": "ref_pkg", "relation": "imports_from", "confidence": "EXTRACTED"}
            ]
        }),
        "links",
    )
    .unwrap();

    // Malformed `}` before `{` in JS import clause must not panic.
    let loader = |rel: &str| (rel == "src/app.js").then(|| "import } { from 'pkg';\n".to_string());
    let report = link(
        &importer,
        "repo-js",
        None,
        &[PackageManifest::new("package.json", r#"{"name":"app"}"#)],
        &[],
        &loader,
    );
    assert_eq!(report.files_with_source, 1);

    // sources_below must stay confined to root across absolute/parent/symlink paths.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/ok.py"), "x = 1\n").unwrap();
    let outside = dir.path().join("secret.py");
    std::fs::write(&outside, "SECRET = 'nope'\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("src/link.py")).unwrap();

    let read = sources_below(&root);
    assert_eq!(read("src/ok.py").as_deref(), Some("x = 1\n"));
    assert_eq!(read("../secret.py"), None);
    assert_eq!(read(outside.to_str().unwrap()), None);
    #[cfg(unix)]
    assert_eq!(read("src/link.py"), None);
}
