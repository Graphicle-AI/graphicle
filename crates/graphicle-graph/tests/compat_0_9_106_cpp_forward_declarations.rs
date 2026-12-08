// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_forward_declarations.py
//! A reachable plain C++ forward declaration denotes its unique class
//! definition (Graphify 0.9.106: dd8a3148, 141e408e, 140435e8, db1271ca).
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, MergeOptions, build_from_json, build_merge};
use graphicle::cpp_reconcile::{cpp_include_path, cpp_reconciliation_paths};
use graphicle::watch::{self, RebuildOptions};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn write(root: &Path, files: &[(&str, &str)]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        })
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

fn run(root: &Path, files: &[(&str, &str)], reverse: bool) -> Value {
    let mut paths = write(root, files);
    if reverse {
        paths.reverse();
    }
    extract(&paths, &options(root)).unwrap()
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn classes<'v>(nodes: &'v Value, name: &str) -> Vec<&'v Value> {
    nodes
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["_callable_class"] == true && n["label"] == name)
        .collect()
}

fn services(result: &Value) -> Vec<&Value> {
    classes(&result["nodes"], "Service")
}

/// `to_json(build_from_json(result))`, read back.
fn persist(result: &Value, root: &Path, path: &Path) -> Value {
    let mut d = Diagnostics::default();
    let g = build_from_json(&mut result.clone(), true, Some(root), &mut d).unwrap();
    save(&g, path)
}

fn save(g: &graphicle::graph::Graph, path: &Path) -> Value {
    let mut d = Diagnostics::default();
    let communities: graphicle::cluster::Communities = vec![];
    graphicle::export::to_json(
        g,
        &communities,
        path,
        &graphicle::export::JsonOptions::default(),
        &mut d,
    )
    .unwrap();
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn links(graph: &Value) -> &[Value] {
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
}

fn sorted_nodes(result: &Value) -> Vec<Value> {
    let mut nodes = result["nodes"].as_array().unwrap().clone();
    nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    nodes
}

#[test]
fn forward_and_reachable_definition_have_one_identity_and_all_sites() {
    let files = [
        ("forward.hpp", "namespace api { class Service; }\n"),
        ("bridge.hpp", "#include \"forward.hpp\"\n"),
        (
            "service.hpp",
            "#include \"bridge.hpp\"\nnamespace api { class Service { public: void Run() {} }; }\n",
        ),
        (
            "use.cpp",
            "#include \"service.hpp\"\nvoid Use(api::Service& s) { s.Run(); }\n",
        ),
    ];
    for reverse in [false, true] {
        let (_dir, root) = tmp();
        let result = run(&root, &files, reverse);
        let owners = services(&result);
        assert_eq!(owners.len(), 1, "{reverse}");
        let owner = owners[0];
        assert_eq!(owner["source_file"], "service.hpp");
        assert_eq!(owner["_cpp_qualified"], "api::Service");
        assert_eq!(
            owner["metadata"]["cpp_declaration_sites"],
            json!([{"source_file": "forward.hpp", "source_location": "L1"}])
        );
        assert_eq!(
            owner["_cpp_reconcile_files"],
            json!(["bridge.hpp", "forward.hpp", "service.hpp"])
        );
        let labels = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap(), n["label"].as_str().unwrap()))
            .collect::<BTreeMap<_, _>>();
        let calls = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "calls")
            .map(|e| {
                (
                    labels[e["source"].as_str().unwrap()],
                    labels[e["target"].as_str().unwrap()],
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(calls, [("Use()", ".Run()")]);
        let mut again = files.iter().map(|(n, _)| root.join(n)).collect::<Vec<_>>();
        again.reverse();
        let again = extract(&again, &options(&root)).unwrap();
        assert_eq!(sorted_nodes(&result), sorted_nodes(&again));
        let persisted = persist(&result, &root, &root.join("graph.json"));
        let saved = persisted["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == owner["id"])
            .unwrap();
        assert_eq!(
            saved["metadata"]["cpp_declaration_sites"],
            owner["metadata"]["cpp_declaration_sites"]
        );
    }
}

#[test]
fn unproven_or_ambiguous_classes_stay_separate() {
    let cases: &[(&[(&str, &str)], usize)] = &[
        (
            &[
                ("forward.hpp", "class Service;"),
                ("service.hpp", "class Service {};"),
            ],
            2,
        ),
        (
            &[
                ("forward.hpp", "namespace other { class Service; }"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\nnamespace api { class Service {}; }",
                ),
            ],
            2,
        ),
        (
            &[
                ("forward.hpp", "class Service;"),
                ("a.hpp", "#include \"forward.hpp\"\nclass Service {};"),
                ("b.hpp", "#include \"forward.hpp\"\nclass Service {};"),
            ],
            3,
        ),
        (
            &[
                ("forward.hpp", "namespace { class Service; }"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\nnamespace { class Service {}; }",
                ),
            ],
            2,
        ),
        (
            &[
                ("forward.hpp", "template<class T> class Service;"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\ntemplate<class T> class Service {};",
                ),
            ],
            2,
        ),
        (
            &[
                ("forward.hpp", "#ifdef FEATURE\nclass Service;\n#endif"),
                ("service.hpp", "#include \"forward.hpp\"\nclass Service {};"),
            ],
            2,
        ),
        (
            &[
                ("forward.hpp", "class Service;"),
                (
                    "service.hpp",
                    "#ifdef FEATURE\n#include \"forward.hpp\"\n#endif\nclass Service {};",
                ),
            ],
            2,
        ),
        (
            &[
                ("service.hpp", "class Service {};"),
                ("service.cpp", "#include \"service.hpp\"\nclass Service {};"),
            ],
            2,
        ),
        (
            &[
                ("service.hpp", "namespace api { class Service; }"),
                (
                    "service.cpp",
                    "#include \"service.hpp\"\nnamespace other { class Service {}; }",
                ),
            ],
            2,
        ),
    ];
    for (files, expected) in cases {
        let (_dir, root) = tmp();
        assert_eq!(
            services(&run(&root, files, false)).len(),
            *expected,
            "{files:?}"
        );
    }
}

#[test]
fn sibling_stems_still_require_include_proof() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            ("service.hpp", "class Service;"),
            ("service.cpp", "#include \"service.hpp\"\nclass Service {};"),
        ],
        false,
    );
    let owners = services(&result);
    assert_eq!(owners.len(), 1);
    assert_eq!(
        owners[0]["metadata"]["cpp_declaration_sites"],
        json!([{"source_file": "service.hpp", "source_location": "L1"}])
    );
}

#[test]
fn conventional_header_guards_allow_the_same_include_proof() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "forward.hpp",
                "// guard comment\n#ifndef FORWARD_HPP\n#define FORWARD_HPP\nclass Service;\n#endif\n",
            ),
            (
                "service.hpp",
                "#ifndef SERVICE_HPP\n#define SERVICE_HPP\n#include \"forward.hpp\"\nclass Service {};\n#endif\n",
            ),
        ],
        false,
    );
    let owners = services(&result);
    assert_eq!(owners.len(), 1);
    assert_eq!(
        owners[0]["metadata"]["cpp_declaration_sites"],
        json!([{"source_file": "forward.hpp", "source_location": "L4"}])
    );
}

#[test]
fn other_conditions_do_not_masquerade_as_header_guards() {
    for forward in [
        "#ifndef FEATURE\nclass Service;\n#endif",
        "#ifndef FEATURE\n#define OTHER\nclass Service;\n#endif",
        "#ifndef FEATURE\n#define FEATURE\nclass Service;\n#else\nclass Other;\n#endif",
        "#ifndef FEATURE\n#define FEATURE\n#ifdef NESTED\nclass Service;\n#endif\n#endif",
        "#ifndef FEATURE\n#define FEATURE\nclass Service;\n#endif\nvoid Outside();",
        "#ifndef FEATURE\n#define FEATURE\n# undef FEATURE\nclass Service;\n#endif",
    ] {
        let (_dir, root) = tmp();
        let result = run(
            &root,
            &[
                ("forward.hpp", forward),
                ("service.hpp", "#include \"forward.hpp\"\nclass Service {};"),
            ],
            false,
        );
        assert_eq!(services(&result).len(), 2, "{forward}");
    }
}

#[test]
fn changed_forward_rebuilds_only_its_group_and_preserves_incoming_edges() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            ("include/forward.hpp", "class Service;"),
            (
                "include/service.hpp",
                "#include \"forward.hpp\"\nclass Service { public: void Run() {} };",
            ),
            (
                "use.cpp",
                "#include \"include/service.hpp\"\nvoid Use(Service& s) { s.Run(); }",
            ),
        ],
        false,
    );
    let graph_path = root.join("graph.json");
    let saved = persist(&result, &root, &graph_path);
    let saved_nodes = saved["nodes"].as_array().unwrap();
    let find = |label: &str| {
        saved_nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap()
            .clone()
    };
    let caller = find("Use()");
    let method = find(".Run()");
    let owner = classes(&saved["nodes"], "Service")[0].clone();
    let path = root.join("include/forward.hpp");
    fs::write(&path, "class Other;").unwrap();
    let updated = extract(
        std::slice::from_ref(&path),
        &ExtractOptions {
            resolution_context_nodes: saved_nodes
                .iter()
                .filter(|n| n["source_file"] != "include/forward.hpp")
                .cloned()
                .collect(),
            resolution_context_edges: links(&saved)
                .iter()
                .filter(|e| e["source_file"] != "include/forward.hpp")
                .cloned()
                .collect(),
            ..options(&root)
        },
    )
    .unwrap();
    let files = updated["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["source_file"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        files,
        BTreeSet::from(["include/forward.hpp", "include/service.hpp"])
    );
    assert!(services(&updated)[0]["metadata"]["cpp_declaration_sites"].is_null());
    let mut d = Diagnostics::default();
    let merged = build_merge(
        &[updated],
        &MergeOptions {
            graph_path: Some(graph_path),
            root: Some(root.clone()),
            ..Default::default()
        },
        &mut d,
        None,
    )
    .unwrap();
    let merged = save(&merged, &root.join("merged.json"));
    assert_eq!(classes(&merged["nodes"], "Service").len(), 1);
    let calls = links(&merged)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].clone(),
                e["target"].clone(),
                e["source_file"].clone(),
                e["source_location"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [(
            caller["id"].clone(),
            method["id"].clone(),
            json!("use.cpp"),
            json!("L2")
        )]
    );
    let merged_nodes = merged["nodes"].as_array().unwrap();
    let merged_caller = merged_nodes
        .iter()
        .find(|n| n["id"] == caller["id"])
        .unwrap();
    assert_eq!(merged_caller, &caller);
    assert!(links(&merged).iter().any(|e| e["source"] == owner["id"]
        && e["target"] == method["id"]
        && e["relation"] == "method"));
    assert!(
        merged_nodes
            .iter()
            .all(|n| n["label"].as_str().is_some_and(|l| !l.is_empty()))
    );
}

#[test]
fn group_refresh_stays_inside_the_permitted_corpus_and_handles_deletions() {
    let (_dir, root) = tmp();
    for name in [
        "forward.hpp",
        "service.hpp",
        "excluded.hpp",
        "unrelated.hpp",
    ] {
        fs::write(root.join(name), "class Service;").unwrap();
    }
    let nodes = [json!({"_cpp_reconcile_files": [
        "forward.hpp", "service.hpp", "excluded.hpp", "../outside.hpp"
    ]})];
    let paths = cpp_reconciliation_paths(
        &[],
        &nodes,
        &root,
        Some(&[root.join("forward.hpp"), root.join("unrelated.hpp")]),
        &[root.join("service.hpp")],
    );
    assert_eq!(paths, [root.join("forward.hpp")]);
}

#[test]
fn external_cache_anchor_keeps_distinct_source_and_include_identities() {
    for included in [false, true] {
        let (_dir, root) = tmp();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let forward = source.join("forward.hpp");
        let definition = source.join("service.hpp");
        fs::write(&forward, "class Service;").unwrap();
        fs::write(
            &definition,
            format!(
                "{}class Service {{}};",
                if included {
                    "#include \"forward.hpp\"\n"
                } else {
                    ""
                }
            ),
        )
        .unwrap();
        let result = extract(
            &[forward, definition],
            &ExtractOptions {
                cache_root: Some(root.join("cache")),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let owners = services(&result);
        assert_eq!(owners.len(), if included { 1 } else { 2 });
        if included {
            assert_eq!(
                owners[0]["metadata"]["cpp_declaration_sites"],
                json!([{"source_file": "../source/forward.hpp", "source_location": "L1"}])
            );
            assert_eq!(
                owners[0]["_cpp_reconcile_files"],
                json!(["../source/forward.hpp", "../source/service.hpp"])
            );
        }
    }
}

#[test]
fn unknown_include_endpoints_never_prove_symbol_equivalence() {
    for (source, target) in [("", ""), ("", "known.hpp"), ("known.hpp", "")] {
        let mut includes = FxHashMap::default();
        includes.insert(source.to_string(), BTreeSet::from([target.to_string()]));
        assert!(cpp_include_path(&includes, source, target).is_empty());
    }
}

fn cli(project: &Path) {
    let out = graphicle::cli::run(
        &["extract", project.to_str().unwrap(), "--code-only"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
    );
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
}

fn rebuild(project: &Path, changed: &Path) {
    let result = watch::rebuild(
        project,
        &RebuildOptions {
            incremental: true,
            changed_paths: Some(vec![changed.to_path_buf()]),
            no_cluster: true,
            acquire_lock: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.success, "{:?}", result.messages);
}

fn stored(project: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
        .unwrap()
}

#[test]
fn persisted_graph_rechecks_the_group_when_a_source_or_proof_changes() {
    for update in ["cli", "watch"] {
        for change in ["forward", "definition", "proof", "delete"] {
            let (_dir, project) = tmp();
            write(
                &project,
                &[
                    ("forward.hpp", "class Service;"),
                    ("bridge.hpp", "#include \"forward.hpp\""),
                    ("service.hpp", "#include \"bridge.hpp\"\nclass Service {};"),
                ],
            );
            cli(&project);
            assert_eq!(classes(&stored(&project)["nodes"], "Service").len(), 1);
            let changed = project.join(match change {
                "forward" => "forward.hpp",
                "proof" => "bridge.hpp",
                _ => "service.hpp",
            });
            match change {
                "delete" => fs::remove_file(&changed).unwrap(),
                "forward" => fs::write(&changed, "class Other;").unwrap(),
                "definition" => fs::write(&changed, "class Service {};").unwrap(),
                _ => fs::write(&changed, "// include removed").unwrap(),
            }
            if update == "cli" {
                cli(&project);
            } else {
                rebuild(&project, &changed);
            }
            let saved = stored(&project);
            let owners = classes(&saved["nodes"], "Service");
            let expected = if matches!(change, "forward" | "delete") {
                1
            } else {
                2
            };
            assert_eq!(owners.len(), expected, "{update} {change}");
            assert!(
                owners
                    .iter()
                    .all(|n| n["metadata"]["cpp_declaration_sites"].is_null()),
                "{update} {change}"
            );
        }
    }
}

#[test]
fn updates_form_new_groups_and_split_new_ambiguities() {
    for update in ["cli", "watch"] {
        for change in ["new-forward", "second-definition"] {
            let (_dir, project) = tmp();
            let forward = if change == "new-forward" {
                "// no forward yet"
            } else {
                "class Service;"
            };
            write(
                &project,
                &[
                    ("forward.hpp", forward),
                    ("service.hpp", "#include \"forward.hpp\"\nclass Service {};"),
                ],
            );
            cli(&project);
            let (name, text) = if change == "new-forward" {
                ("forward.hpp", "class Service;")
            } else {
                ("other.hpp", "class Service {};")
            };
            let changed = project.join(name);
            fs::write(&changed, text).unwrap();
            if update == "cli" {
                cli(&project);
            } else {
                rebuild(&project, &changed);
            }
            let saved = stored(&project);
            let owners = classes(&saved["nodes"], "Service");
            let expected = if change == "new-forward" { 1 } else { 3 };
            assert_eq!(owners.len(), expected, "{update} {change}");
            let sites = &owners[0]["metadata"]["cpp_declaration_sites"];
            let has_sites = sites.as_array().is_some_and(|a| !a.is_empty());
            assert_eq!(has_sites, change == "new-forward", "{update} {change}");
        }
    }
}

#[test]
fn same_stem_conflicts_keep_distinct_class_member_ids_and_provenance_after_export() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            ("service.hpp", "class Service { public: void Run() {} };"),
            (
                "service.cpp",
                "#include \"service.hpp\"\nclass Service { public: void Run() {} };",
            ),
        ],
        false,
    );
    let saved = persist(&result, &root, &root.join("graph.json"));
    let owners = classes(&saved["nodes"], "Service");
    assert_eq!(
        owners
            .iter()
            .map(|n| n["id"].as_str())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert_eq!(
        owners
            .iter()
            .map(|n| n["source_file"].as_str().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["service.hpp", "service.cpp"])
    );
    let nodes = saved["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect::<BTreeMap<_, _>>();
    let members = links(&saved)
        .iter()
        .filter(|e| e["relation"] == "method")
        .collect::<Vec<_>>();
    assert_eq!(
        members
            .iter()
            .map(|e| e["target"].as_str())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert!(
        members
            .iter()
            .all(|e| nodes[e["source"].as_str().unwrap()]["source_file"]
                == nodes[e["target"].as_str().unwrap()]["source_file"])
    );
}

#[test]
fn recovered_conditional_facts_do_not_become_equivalence_evidence() {
    let (_dir, root) = tmp();
    let condition = json!([{"group_line": 1, "branch": 0}]);
    let mut nodes = vec![
        json!({"id": "forward", "source_file": "forward.hpp", "_callable_class": true,
               "_cpp_qualified": "Service", "_cpp_class_kind": "forward",
               "metadata": {"cpp_conditions": condition}}),
        json!({"id": "definition", "source_file": "service.hpp", "_callable_class": true,
               "_cpp_qualified": "Service", "_cpp_class_kind": "definition"}),
    ];
    let mut edges = vec![json!({"source": "file", "target": "forward-file",
        "source_file": "service.hpp", "target_file": "forward.hpp",
        "relation": "imports", "_cpp_include_proof": true})];
    graphicle::cpp_reconcile::merge_cpp_forward_classes(&mut nodes, &mut edges, &[], &[], &root);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["metadata"]["cpp_conditions"], condition);
}
