// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_member_declaration_identity.py
//! A proven zero-argument member declaration and its out-of-line definition
//! share one identity, without overload guessing (Graphify 0.9.106:
//! c7141279, a5e19b59, 78f65f6c, cbadcd3f; 0.9.109: 8511aff1).
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, build_from_json};
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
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
    let mut paths = files
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        })
        .collect::<Vec<_>>();
    if reverse {
        paths.reverse();
    }
    extract(&paths, &options(root)).unwrap()
}

fn members(nodes: &Value) -> Vec<&Value> {
    nodes
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            let label = n["label"].as_str().unwrap_or("");
            label == ".Run()" || label.ends_with("::Run()")
        })
        .collect()
}

fn folded(member: &Value) -> bool {
    member["definition_file"]
        .as_str()
        .is_some_and(|f| !f.is_empty())
}

fn links(graph: &Value) -> &[Value] {
    graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
}

fn persist(result: &Value, root: &Path) -> Value {
    let mut d = Diagnostics::default();
    let g = build_from_json(&mut result.clone(), true, Some(root), &mut d).unwrap();
    let path = root.join("graph.json");
    let communities: graphicle::cluster::Communities = vec![];
    graphicle::export::to_json(
        &g,
        &communities,
        &path,
        &graphicle::export::JsonOptions::default(),
        &mut d,
    )
    .unwrap();
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn sorted_nodes(result: &Value) -> Vec<Value> {
    let mut nodes = result["nodes"].as_array().unwrap().clone();
    nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    nodes
}

#[test]
fn zero_argument_member_preserves_both_sites_and_body_calls() {
    let files = [
        (
            "api.hpp",
            "namespace api { class Service { public: int Run() const & noexcept; }; }",
        ),
        (
            "implementation.cpp",
            "#include \"api.hpp\"\nint Assist() { return 1; }\nint api::Service::Run() const & noexcept { return Assist(); }",
        ),
        (
            "use.cpp",
            "#include \"api.hpp\"\nint Use(api::Service& s) { return s.Run(); }",
        ),
    ];
    for reverse in [false, true] {
        let (_dir, root) = tmp();
        let result = run(&root, &files, reverse);
        let found = members(&result["nodes"]);
        assert_eq!(found.len(), 1, "{reverse}");
        let member = found[0];
        assert_eq!(member["source_file"], "api.hpp");
        assert_eq!(member["source_location"], "L1");
        assert_eq!(member["definition_file"], "implementation.cpp");
        assert_eq!(member["definition_location"], "L3");
        assert_eq!(member["label"], ".Run()");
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
            .collect::<BTreeSet<_>>();
        assert!(calls.contains(&("Use()", ".Run()")), "{calls:?}");
        assert!(calls.contains(&(".Run()", "Assist()")), "{calls:?}");
        let mut again = files.iter().map(|(n, _)| root.join(n)).collect::<Vec<_>>();
        again.reverse();
        let again = extract(&again, &options(&root)).unwrap();
        assert_eq!(sorted_nodes(&result), sorted_nodes(&again));
        let saved = persist(&result, &root);
        let saved = members(&saved["nodes"]);
        assert_eq!(saved[0]["definition_file"], "implementation.cpp");
        assert_eq!(saved[0]["definition_location"], "L3");
    }
}

#[test]
fn literal_return_shapes_and_conventional_guards_are_supported() {
    for returns in ["void", "int", "const int*", "int&"] {
        let (_dir, root) = tmp();
        let header = format!(
            "#ifndef API_HPP\n#define API_HPP\nnamespace api {{ class Service {{ public: {returns} Run() noexcept(false); }}; }}\n#endif"
        );
        let source = format!(
            "#include \"api.hpp\"\n{returns} api::Service::Run() noexcept(false) {{ throw 1; }}"
        );
        let result = run(
            &root,
            &[("api.hpp", &header), ("implementation.cpp", &source)],
            false,
        );
        let found = members(&result["nodes"]);
        assert_eq!(found.len(), 1, "{returns}");
        assert_eq!(
            found[0]["definition_file"], "implementation.cpp",
            "{returns}"
        );
    }
}

#[test]
fn signature_family_or_condition_uncertainty_does_not_merge() {
    for (declaration, definition) in [
        ("int Run();", "long api::Service::Run() {}"),
        ("int Run() const;", "int api::Service::Run() {}"),
        ("int Run() &;", "int api::Service::Run() && {}"),
        (
            "int Run() noexcept;",
            "int api::Service::Run() noexcept(false) {}",
        ),
        ("int* Run();", "int& api::Service::Run() {}"),
        ("int Run(); int Run(int);", "int api::Service::Run() {}"),
        ("int Run(int);", "int api::Service::Run(int n) {}"),
        (
            "template<class T> int Run();",
            "template<class T> int api::Service::Run() {}",
        ),
        ("int Run() = 0;", "int api::Service::Run() {}"),
        (
            "#ifdef FEATURE\nint Run();\n#endif",
            "int api::Service::Run() {}",
        ),
    ] {
        let (_dir, root) = tmp();
        let header = format!("namespace api {{ class Service {{ public:\n{declaration}\n}}; }}");
        let source = format!("#include \"api.hpp\"\n{definition}");
        let result = run(
            &root,
            &[("api.hpp", &header), ("implementation.cpp", &source)],
            false,
        );
        assert!(
            !members(&result["nodes"]).into_iter().any(folded),
            "{declaration} / {definition}"
        );
    }
}

/// `Run` / `_Run` once shared one node carrying two member records, so the
/// fold refused it. They are separate members now (Graphify 0.9.109,
/// 8511aff1): `Run` folds with its exact definition, `_Run` stays an
/// unmerged declaration of its own.
#[test]
fn underscore_twin_keeps_its_own_node_and_does_not_block_the_fold() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "api.hpp",
                "namespace api { class Service { public:\nint Run(); int _Run();\n}; }",
            ),
            (
                "implementation.cpp",
                "#include \"api.hpp\"\nint api::Service::Run() {}",
            ),
        ],
        false,
    );
    let run = members(&result["nodes"]);
    assert_eq!(run.len(), 1);
    assert_eq!(run[0]["definition_file"], "implementation.cpp");
    let twin = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == "._Run()")
        .collect::<Vec<_>>();
    assert_eq!(twin.len(), 1);
    assert!(!folded(twin[0]));
}

#[test]
fn unproven_includes_multiple_definitions_and_owners_stay_separate() {
    let api = "namespace api { class Service { public: void Run(); }; }";
    let cases: &[&[(&str, &str)]] = &[
        &[
            ("api.hpp", api),
            ("implementation.cpp", "void api::Service::Run() {}"),
        ],
        &[
            ("api.hpp", api),
            (
                "implementation.cpp",
                "#ifdef FEATURE\n#include \"api.hpp\"\n#endif\nvoid api::Service::Run() {}",
            ),
        ],
        &[
            ("api.hpp", api),
            ("a.cpp", "#include \"api.hpp\"\nvoid api::Service::Run() {}"),
            ("b.cpp", "#include \"api.hpp\"\nvoid api::Service::Run() {}"),
        ],
        &[
            ("api.hpp", api),
            ("other.hpp", api),
            (
                "implementation.cpp",
                "#include \"api.hpp\"\n#include \"other.hpp\"\nvoid api::Service::Run() {}",
            ),
        ],
    ];
    for files in cases {
        let (_dir, root) = tmp();
        let result = run(&root, files, false);
        let found = members(&result["nodes"]);
        assert!(found.len() > 1, "{files:?}");
        assert!(!found.into_iter().any(folded), "{files:?}");
    }
}

#[test]
fn sibling_stem_does_not_bypass_qualifier_uncertainty() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "service.hpp",
                "class Service { public: void Run() const; };",
            ),
            (
                "service.cpp",
                "#include \"service.hpp\"\nvoid Service::Run() {}",
            ),
        ],
        false,
    );
    let found = members(&result["nodes"]);
    assert_eq!(
        found
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert_eq!(
        found
            .iter()
            .map(|n| n["source_file"].as_str().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["service.hpp", "service.cpp"])
    );
    assert!(!found.into_iter().any(folded));
}

fn record_sites(member: &Value) -> Vec<(String, String)> {
    member["_cpp_member_records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["kind"].as_str().unwrap().to_string(),
                r["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn sites() -> Vec<(String, String)> {
    vec![
        ("declaration".into(), "L1".into()),
        ("definition".into(), "L2".into()),
    ]
}

#[test]
fn same_file_pair_keeps_both_exact_syntax_records() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[(
            "api.cpp",
            "class Service { public: int Run(); };\nint Service::Run() { return 1; }",
        )],
        false,
    );
    let found = members(&result["nodes"]);
    assert_eq!(found.len(), 1);
    assert_eq!(record_sites(found[0]), sites());
}

#[test]
fn same_file_mismatched_signatures_keep_both_uncertain_records() {
    for definition in [
        "long Service::Run() { return 1; }",
        "int Service::Run() const { return 1; }",
        "int Service::Run() noexcept { return 1; }",
    ] {
        let (_dir, root) = tmp();
        let source = format!("class Service {{ public: int Run(); }};\n{definition}");
        let result = run(&root, &[("api.cpp", &source)], false);
        let found = members(&result["nodes"]);
        assert_eq!(found.len(), 1, "{definition}");
        assert_eq!(record_sites(found[0]), sites());
        let records = found[0]["_cpp_member_records"].as_array().unwrap();
        assert_ne!(records[0]["signature"], records[1]["signature"]);
        assert!(found[0].get("definition_file").is_none());
    }
}

#[test]
fn reconciled_body_binds_its_own_member_before_a_same_named_free_function() {
    let (_dir, root) = tmp();
    let result = run(
        &root,
        &[
            (
                "api.hpp",
                "class Service { public: void Run(); void Say(); };",
            ),
            (
                "implementation.cpp",
                "#include \"api.hpp\"\nvoid Service::Run() { Say(); }\nvoid Service::Say() {}",
            ),
            ("unrelated.cpp", "void Say() {}"),
        ],
        false,
    );
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect::<BTreeMap<_, _>>();
    let run_id = &members(&result["nodes"])[0]["id"];
    let calls = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && e["source"] == *run_id)
        .map(|e| nodes[e["target"].as_str().unwrap()])
        .collect::<Vec<_>>();
    assert_eq!(
        calls.iter().map(|n| &n["label"]).collect::<Vec<_>>(),
        [&json!(".Say()")]
    );
    assert_eq!(calls[0]["source_file"], "api.hpp");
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

#[test]
fn incremental_updates_recheck_member_proofs_and_keep_incoming_calls() {
    for update in ["cli", "watch"] {
        for change in [
            "body",
            "qualifier",
            "delete",
            "new-definition",
            "second-definition",
        ] {
            let (_dir, project) = tmp();
            let mut files = vec![
                (
                    "api.hpp",
                    "namespace api { class Service { public: int Run(); }; }",
                ),
                (
                    "use.cpp",
                    "#include \"api.hpp\"\nint Use(api::Service& s) { return s.Run(); }",
                ),
            ];
            if change != "new-definition" {
                files.push((
                    "implementation.cpp",
                    "#include \"api.hpp\"\nint api::Service::Run() { return 1; }",
                ));
            }
            run(&project, &files, false);
            cli(&project);
            let changed = project.join(match change {
                "qualifier" => "api.hpp",
                "second-definition" => "other.cpp",
                _ => "implementation.cpp",
            });
            match change {
                "delete" => fs::remove_file(&changed).unwrap(),
                "qualifier" => fs::write(
                    &changed,
                    "namespace api { class Service { public: int Run() const; }; }",
                )
                .unwrap(),
                _ => fs::write(
                    &changed,
                    "#include \"api.hpp\"\nint api::Service::Run() { return 2; }",
                )
                .unwrap(),
            }
            if update == "cli" {
                cli(&project);
            } else {
                let result = watch::rebuild(
                    &project,
                    &RebuildOptions {
                        incremental: true,
                        changed_paths: Some(vec![changed.clone()]),
                        no_cluster: true,
                        acquire_lock: false,
                        ..Default::default()
                    },
                )
                .unwrap();
                assert!(result.success, "{:?}", result.messages);
            }
            let saved: Value = serde_json::from_str(
                &fs::read_to_string(project.join(".graphicle/graph.json")).unwrap(),
            )
            .unwrap();
            let found = members(&saved["nodes"]);
            let expected = match change {
                "qualifier" => 2,
                "second-definition" => 3,
                _ => 1,
            };
            assert_eq!(found.len(), expected, "{update} {change}");
            let merged = matches!(change, "body" | "new-definition");
            assert_eq!(found.iter().any(|n| folded(n)), merged, "{update} {change}");
            if merged {
                assert!(
                    links(&saved).iter().any(|e| e["relation"] == "calls"
                        && e["source"] == "use_use"
                        && e["target"] == found[0]["id"]),
                    "{update} {change}"
                );
            }
        }
    }
}

#[test]
fn unreachable_class_forward_does_not_block_the_member_fold() {
    let elsewhere = "namespace api { class Service; }\nstruct Holder { api::Service* service; };";
    let cases: &[&[(&str, &str)]] = &[
        &[("elsewhere.hpp", elsewhere)],
        &[
            ("elsewhere.hpp", elsewhere),
            (
                "another.hpp",
                "namespace api { class Service; }\nint Count(api::Service*);",
            ),
        ],
    ];
    for forwards in cases {
        for reverse in [false, true] {
            let (_dir, root) = tmp();
            let mut files = vec![
                (
                    "api.hpp",
                    "namespace api { class Service { public: void Run(); }; }",
                ),
                (
                    "implementation.cpp",
                    "#include \"api.hpp\"\nvoid api::Service::Run() {}",
                ),
            ];
            files.extend(forwards.iter().copied());
            let result = run(&root, &files, reverse);
            let found = members(&result["nodes"]);
            assert_eq!(found.len(), 1, "{forwards:?} {reverse}");
            assert_eq!(found[0]["source_file"], "api.hpp");
            assert_eq!(found[0]["definition_file"], "implementation.cpp");
            assert_eq!(found[0]["definition_location"], "L2");
            let mut classes = result["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|n| n["label"] == "Service")
                .map(|n| n["source_file"].as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            classes.sort();
            let mut expected = vec!["api.hpp".to_string()];
            expected.extend(forwards.iter().map(|(n, _)| n.to_string()));
            expected.sort();
            assert_eq!(classes, expected);
        }
    }
}

#[test]
fn class_forward_beside_an_uncertain_owner_still_blocks_the_member_fold() {
    for rival in [
        "namespace api { template<class T> class Service { public: void Run(); }; }",
        "#ifdef FEATURE\nnamespace api { class Service { public: void Run(); }; }\n#endif",
    ] {
        let (_dir, root) = tmp();
        let result = run(
            &root,
            &[
                (
                    "api.hpp",
                    "namespace api { class Service { public: void Run(); }; }",
                ),
                (
                    "implementation.cpp",
                    "#include \"api.hpp\"\nvoid api::Service::Run() {}",
                ),
                ("elsewhere.hpp", "namespace api { class Service; }"),
                ("rival.hpp", rival),
            ],
            false,
        );
        assert!(
            !members(&result["nodes"]).into_iter().any(folded),
            "{rival}"
        );
    }
}
