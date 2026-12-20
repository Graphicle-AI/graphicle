// Adapted from Graphify 0.9.130 (e4816ed7, #5969), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_build.py, tests/test_terse_commands.py,
// tests/test_update_incremental.py
//! A Python function calling the same callee more than once keeps every
//! call site: the repeats go to the edge's `also_seen`, through the edge
//! dedupe, the build, a replayed extraction and an incremental rebuild, so
//! `callers` lists each site and the source scan finds no false graph miss.
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, build_from_json, dedupe_edges};
use graphicle::terse::{self, TerseGraph};
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// `(file, line)` of an edge's own site and each `also_seen` entry.
fn sites(edge: &Value) -> BTreeSet<(String, u64)> {
    let line = |v: &Value| {
        v["source_location"]
            .as_str()
            .and_then(|l| l.trim_start_matches('L').parse().ok())
            .unwrap_or(0)
    };
    let own = edge["source_file"].as_str().unwrap_or("").to_string();
    let mut out = BTreeSet::from([(own.clone(), line(edge))]);
    for ev in edge["also_seen"].as_array().into_iter().flatten() {
        let f = ev["source_file"]
            .as_str()
            .filter(|f| !f.is_empty())
            .unwrap_or(&own);
        out.insert((f.to_string(), line(ev)));
    }
    out
}

#[test]
fn dedupe_edges_retains_unique_locations_and_existing_also_seen() {
    let edges = vec![
        json!({"source": "a", "target": "b", "relation": "calls", "source_file": "caller.py", "source_location": "L3"}),
        json!({"source": "a", "target": "b", "relation": "calls", "source_file": "caller.py", "source_location": "L4",
               "also_seen": [{"source_file": "caller.py", "source_location": "L5"}]}),
    ];
    let once = dedupe_edges(&edges).unwrap();
    assert_eq!(once.len(), 1);
    assert_eq!(once[0]["source_location"], "L3");
    assert_eq!(
        once[0]["also_seen"],
        json!([
            {"source_file": "caller.py", "source_location": "L4"},
            {"source_file": "caller.py", "source_location": "L5"},
        ])
    );
    let mut twice_input = once.clone();
    twice_input.extend(edges);
    let again = dedupe_edges(&twice_input).unwrap();
    assert_eq!(again, once);
    assert_eq!(again[0]["also_seen"].as_array().unwrap().len(), 2);
}

fn run_extract(paths: &[std::path::PathBuf], root: &Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn repeated_python_calls_keep_all_sites_and_real_missing_callers() {
    let cases = [
        (
            "import prices as provider\n",
            "provider.signal({value})",
            "calls",
        ),
        ("from prices import signal\n", "signal({value})", "calls"),
        ("", "signal({value})", "calls"),
        (
            "import prices as provider\n",
            "[provider.signal]",
            "indirect_call",
        ),
        (
            "from prices import signal\n",
            "submit(signal)",
            "indirect_call",
        ),
        ("", "submit(signal)", "indirect_call"),
    ];
    for (import_line, call, relation) in cases {
        for clustered in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let helper = root.join("prices.py");
            fs::write(&helper, "def signal(value):\n    return value\n").unwrap();
            let caller = root.join("caller.py");
            let (mut text, paths, start) = if import_line.is_empty() {
                (
                    "def signal(value):\n    return value\n\n".to_string(),
                    vec![caller.clone()],
                    5u64,
                )
            } else {
                (
                    import_line.to_string(),
                    vec![helper.clone(), caller.clone()],
                    3u64,
                )
            };
            let at = |v: u32| call.replace("{value}", &v.to_string());
            text.push_str(&format!(
                "def run():\n    {}\n    {}\n    return {}\n",
                at(1),
                at(2),
                at(3)
            ));
            fs::write(&caller, text).unwrap();
            let case = format!("{import_line:?} {call} clustered={clustered}");

            let mut extraction = run_extract(&paths, &root);
            let id_of = |x: &Value, label: &str| {
                x["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|n| n["label"] == label)
                    .and_then(|n| n["id"].as_str())
                    .unwrap()
                    .to_string()
            };
            let (target, source) = (id_of(&extraction, "signal()"), id_of(&extraction, "run()"));
            extraction["edges"] =
                json!(dedupe_edges(extraction["edges"].as_array().unwrap()).unwrap());
            let matching = |x: &Value| -> Vec<Value> {
                x["edges"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| {
                        e["source"] == source.as_str()
                            && e["target"] == target.as_str()
                            && e["relation"] == relation
                    })
                    .cloned()
                    .collect()
            };
            let calls = matching(&extraction);
            assert_eq!(calls.len(), 1, "{case}: {calls:?}");
            let want: BTreeSet<(String, u64)> = (start..start + 3)
                .map(|l| ("caller.py".to_string(), l))
                .collect();
            assert_eq!(sites(&calls[0]), want, "{case}");

            let mut replay = run_extract(&paths, &root);
            replay["edges"] = json!(dedupe_edges(replay["edges"].as_array().unwrap()).unwrap());
            let replay_calls = matching(&replay);
            assert_eq!(replay_calls.len(), 1, "{case}");
            assert_eq!(sites(&replay_calls[0]), sites(&calls[0]), "{case}");

            let raw = if clustered {
                let mut x = extraction.clone();
                build_from_json(&mut x, true, Some(&root), &mut Diagnostics::default())
                    .unwrap()
                    .to_node_link("links")
            } else {
                let mut raw = extraction.clone();
                raw["links"] = raw["edges"].clone();
                raw
            };
            let graph = TerseGraph::new(&raw, &root);
            let r = terse::cmd_callers(&graph, "signal", 1);
            assert_eq!(r.code, 0, "{case}: {}", r.err);
            assert!(r.out.contains("source scan agrees"), "{case}: {}", r.out);
            assert!(!r.out.contains("graph-miss"), "{case}: {}", r.out);
            for line in start..start + 3 {
                assert!(
                    r.out.contains(&format!("caller.py:{line}  run()")),
                    "{case}: {}",
                    r.out
                );
            }

            let module = if import_line.is_empty() {
                "caller"
            } else {
                "prices"
            };
            fs::write(
                root.join("missing.py"),
                format!("from {module} import signal\ndef unseen():\n    return signal(4)\n"),
            )
            .unwrap();
            let r = terse::cmd_callers(&graph, "signal", 1);
            assert_eq!(r.code, 0, "{case}");
            assert!(
                r.out.contains("source scan found 1 call line(s)"),
                "{case}: {}",
                r.out
            );
            assert!(r.out.contains("missing.py:3"), "{case}: {}", r.out);
        }
    }
}

#[test]
fn incremental_repeated_calls_keep_current_sites_without_false_misses() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("corpus");
    fs::create_dir_all(root.join("src")).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(
            root.join("src").join(format!("{name}.py")),
            format!("def f{name}():\n    return 1\n"),
        )
        .unwrap();
    }
    let caller = root.join("src").join("uses.py");
    fs::write(
        &caller,
        "from src.a import fa\n\ndef use():\n    return fa()\n",
    )
    .unwrap();
    let full = RebuildOptions {
        acquire_lock: false,
        ..Default::default()
    };
    assert!(watch::rebuild(&root, &full).unwrap().success);
    for (source, lines) in [
        (
            "from src.a import fa\n\ndef use():\n    fa()\n    fa()\n    return fa()\n",
            vec![4u64, 5, 6],
        ),
        (
            "from src.a import fa\n\n\ndef use():\n\n\n    return fa()\n",
            vec![7],
        ),
    ] {
        fs::write(&caller, source).unwrap();
        let options = RebuildOptions {
            incremental: true,
            acquire_lock: false,
            ..Default::default()
        };
        let result = watch::rebuild(&root, &options).unwrap();
        assert!(result.success, "{:?}", result.messages);
        let raw: Value = serde_json::from_str(
            &fs::read_to_string(
                root.join(graphicle::paths::OUT_DIR.as_str())
                    .join("graph.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let label = |id: &Value| {
            raw["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|n| n["id"] == *id)
                .map(|n| n["label"].as_str().unwrap_or("").to_string())
                .unwrap_or_default()
        };
        let calls: Vec<&Value> = raw["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["relation"] == "calls"
                    && label(&e["source"]) == "use()"
                    && label(&e["target"]) == "fa()"
            })
            .collect();
        assert_eq!(calls.len(), 1, "{source}: {calls:?}");
        let want: BTreeSet<(String, u64)> = lines
            .iter()
            .map(|l| ("src/uses.py".to_string(), *l))
            .collect();
        assert_eq!(sites(calls[0]), want, "{source}");
        let r = terse::cmd_callers(&TerseGraph::new(&raw, &root), "fa", 1);
        assert_eq!(r.code, 0);
        assert!(r.out.contains("source scan agrees"), "{source}: {}", r.out);
        assert!(!r.out.contains("graph-miss"), "{source}: {}", r.out);
    }
}
