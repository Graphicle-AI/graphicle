// Adapted from Graphify 0.9.133 (7c062b85, #6236; 94613e92, #6276; 07125b85,
// #6278; 4eb6f8d3, #6261; 4d9b634b, #6271; 1af0664d, #6177), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_added_import_target.py,
// tests/test_incremental_sql_deleted_target.py,
// tests/test_python_uses_from_unchanged_module.py,
// tests/test_py_incremental_shadowing_module.py,
// tests/test_java_incremental_provider_edit.py,
// tests/test_watch_graph_comparison.py
//! The unchanged files an incremental run must read again, so its graph
//! equals a full build's, and the comparison that tells whether the graph
//! changed.
mod compat133;
use compat133::*;
use graphicle::api::{ExtractOptions, extract};
use graphicle::watch;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[test]
fn java_restored_import_with_a_same_named_file_in_another_package() {
    let provider = "package lib;\npublic class Prefs { public static int get() { return 1; } }\n";
    let (_, edges) = matches_full_build(
        &[
            (
                "store/Policy.java",
                "package store;\nimport lib.Prefs;\nclass Policy { int load() { return Prefs.get(); } }\n",
            ),
            (
                "other/Prefs.java",
                "package other;\npublic class Prefs { public static int get() { return 2; } }\n",
            ),
        ],
        &[
            &[("lib/Prefs.java", Some(provider))],
            &[("lib/Prefs.java", None)],
            &[("lib/Prefs.java", Some(provider))],
        ],
    );
    assert!(
        edges.contains(&edge(
            "store_policy_policy_load",
            "lib_prefs_prefs_get",
            "calls",
            "EXTRACTED"
        )),
        "{edges:?}"
    );
}

/// A temporary project of empty files and the identity upstream's tests use.
struct Stored {
    _dir: tempfile::TempDir,
    root: PathBuf,
    code: Vec<PathBuf>,
}

impl Stored {
    fn new(files: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for rel in files {
            apply(&root, &[(*rel, Some(""))]);
        }
        let code = files.iter().map(|rel| root.join(rel)).collect();
        Self {
            _dir: dir,
            root,
            code,
        }
    }
    fn identity(&self, source: &str) -> Option<String> {
        (!source.is_empty()).then(|| self.root.join(source).to_string_lossy().replace('\\', "/"))
    }
    fn names(&self, found: Vec<PathBuf>) -> Vec<String> {
        found
            .iter()
            .map(|p| {
                p.strip_prefix(&self.root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }
}

#[test]
fn java_file_alias_widens_only_matching_java_importers() {
    let stored = Stored::new(&[
        "Policy.java",
        "Other.java",
        "Caller.kt",
        "NonImport.java",
        "other/Prefs.java",
        "lib/Prefs.java",
    ]);
    let nodes = [
        json!({"id": "other_prefs", "source_file": "other/Prefs.java", "label": "other/Prefs.java"}),
    ];
    let edges: Vec<Value> = [
        ("Policy.java", "imports"),
        ("Caller.kt", "imports"),
        ("NonImport.java", "calls"),
    ]
    .iter()
    .map(|(file, relation)| {
        json!({"source_file": file, "target": "other_prefs", "relation": relation, "_origin": "ast"})
    })
    .collect();
    let partners = |added: &str| {
        stored.names(watch::added_import_partners(
            &[stored.root.join(added)],
            &stored.code,
            &nodes,
            &edges,
            &|sf| stored.identity(sf),
            &|_| false,
        ))
    };
    assert_eq!(partners("lib/Prefs.java"), ["Policy.java"]);
    assert!(partners("Other.java").is_empty());
    assert!(partners("other/Prefs.java").is_empty());
}

const USERS: &str = "CREATE TABLE users (id INT PRIMARY KEY);\n";
const T: &str = "CREATE TABLE t (id INT);\n";

#[test]
fn deleting_a_referenced_sql_definition_matches_a_full_build() {
    // (files, file to delete, referrer, the stub it keeps, relation)
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str, &'a str, &'a str);
    let cases: [Case<'_>; 6] = [
        (
            &[
                ("schema/users.sql", USERS),
                (
                    "schema/orders.sql",
                    "CREATE TABLE orders (id INT PRIMARY KEY, user_id INT REFERENCES users(id));\n",
                ),
            ],
            "schema/users.sql",
            "schema_orders_orders",
            "users",
            "references",
        ),
        (
            &[
                ("t.sql", T),
                ("v.sql", "CREATE VIEW v AS SELECT id FROM t;\n"),
            ],
            "t.sql",
            "v_v",
            "t",
            "reads_from",
        ),
        (
            &[
                ("t.sql", T),
                (
                    "p.sql",
                    "CREATE PROCEDURE p() LANGUAGE sql AS $$ INSERT INTO t (id) VALUES (1); $$;\n",
                ),
            ],
            "t.sql",
            "p_p",
            "t",
            "writes_to",
        ),
        (
            &[
                ("t.sql", T),
                (
                    "g.sql",
                    "CREATE TRIGGER tg AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();\n",
                ),
            ],
            "t.sql",
            "g_tg",
            "t",
            "triggers",
        ),
        (
            &[("t.sql", T), ("g.sql", "CREATE INDEX ix ON t (id);\n")],
            "t.sql",
            "g_ix",
            "t",
            "indexes",
        ),
        (
            &[
                ("schema/users.sql", USERS),
                (
                    "schema/items.sql",
                    "CREATE TABLE items (id INT PRIMARY KEY);\n",
                ),
                (
                    "schema/orders.sql",
                    "CREATE TABLE orders (id INT PRIMARY KEY, user_id INT REFERENCES users(id), item_id INT REFERENCES items(id));\n",
                ),
            ],
            "schema/users.sql",
            "schema_orders_orders",
            "users",
            "references",
        ),
    ];
    for (files, gone, referrer, stub, relation) in cases {
        let (nodes, edges) = matches_full_build(files, &[&[(gone, None)]]);
        assert!(nodes.contains(stub), "{relation}: {nodes:?}");
        assert!(
            edges.contains(&edge(referrer, stub, relation, "EXTRACTED")),
            "{relation}: {edges:?}"
        );
    }
}

#[test]
fn only_a_sql_referrer_of_a_deleted_file_is_a_partner() {
    let stored = Stored::new(&["orders.sql", "audit.sql", "notes.sql", "use.py"]);
    let nodes: Vec<Value> = [
        ("users_users", "users.sql"),
        ("orders_orders", "orders.sql"),
        ("audit_audit", "audit.sql"),
        ("notes", "notes.sql"),
        ("notes_n", "notes.sql"),
        ("lib_f", "lib.py"),
        ("use_run", "use.py"),
    ]
    .iter()
    .map(|(id, file)| json!({"id": id, "source_file": file}))
    .collect();
    let edges: Vec<Value> = [
        ("orders_orders", "users_users", "references", "orders.sql"),
        // The referrer's own nodes survive, so the widening does not chain.
        ("audit_audit", "orders_orders", "references", "audit.sql"),
        ("notes", "notes_n", "contains", "notes.sql"),
        ("use_run", "lib_f", "calls", "use.py"),
    ]
    .iter()
    .map(|(s, t, r, f)| json!({"source": s, "target": t, "relation": r, "source_file": f}))
    .collect();
    for (deleted, expected) in [("users.sql", vec!["orders.sql"]), ("lib.py", vec![])] {
        let found = watch::invalidated_import_partners(
            &[],
            &BTreeSet::from([stored.identity(deleted).unwrap()]),
            &stored.code,
            &nodes,
            &edges,
            &|sf| stored.identity(sf),
            &|_| false,
        );
        assert_eq!(stored.names(found), expected, "{deleted}");
    }
}

fn partners(
    stored: &Stored,
    changed: &str,
    nodes: &[Value],
    edges: &[Value],
    excluded: &str,
) -> Vec<String> {
    let excluded = stored.root.join(excluded);
    stored.names(watch::incremental_partners(
        &[stored.root.join(changed)],
        &BTreeSet::new(),
        &stored.code,
        nodes,
        edges,
        &|sf| stored.identity(sf),
        &stored.root,
        &|p: &Path| p == excluded,
    ))
}

#[test]
fn provider_edit_selection_stays_with_eligible_importers() {
    let names = [
        "lib/Sub.java",
        "app/Use.java",
        "app/Unrelated.java",
        "other.py",
    ];
    let stored = Stored::new(&names);
    let nodes: Vec<Value> = names
        .iter()
        .map(|name| json!({"id": name, "source_file": name, "label": name}))
        .collect();
    let edges = [
        json!({"source": "app/Use.java", "target": "lib/Sub.java", "relation": "imports",
               "source_file": "app/Use.java", "_origin": "ast"}),
    ];
    let of = |changed: &str, excluded: &str| partners(&stored, changed, &nodes, &edges, excluded);
    assert_eq!(of("lib/Sub.java", "none"), ["app/Use.java"]);
    assert!(of("lib/Sub.java", "app/Use.java").is_empty());
    assert!(of("other.py", "none").is_empty());
}

#[test]
fn package_peers_use_recorded_membership() {
    for package in ["lib", ""] {
        let names = ["lib/Sub.java", "elsewhere/Use.java", "lib/Unrelated.java"];
        let stored = Stored::new(&names);
        let nodes: Vec<Value> = names
            .iter()
            .map(|name| {
                let package = if name.ends_with("Unrelated.java") {
                    "other"
                } else {
                    package
                };
                json!({"id": name, "source_file": name, "label": name,
                       "_java_type": {"package": package}})
            })
            .collect();
        let of = |excluded: &str| partners(&stored, "lib/Sub.java", &nodes, &[], excluded);
        assert_eq!(of("none"), ["elsewhere/Use.java"], "{package}");
        assert!(of("elsewhere/Use.java").is_empty(), "{package}");
    }
}

#[test]
fn static_method_hiding_matches_a_fresh_graph() {
    let base = "package lib;\npublic class Base { public static int leaf() { return 1; } }\n";
    let plain = "package lib;\npublic class Sub extends Base {}\n";
    let hiding =
        "package lib;\npublic class Sub extends Base { public static int leaf() { return 2; } }\n";
    let facade = "package bridge;\nimport lib.Sub;\npublic class Facade extends Sub {}\n";
    let user = |header: &str, owner: &str| {
        format!(
            "{header}public class Use {{ public static int run() {{ return {owner}.leaf(); }} }}\n"
        )
    };
    let direct = user("package app;\nimport lib.Sub;\n", "Sub");
    let transitive = user("package app;\nimport bridge.Facade;\n", "Facade");
    let same_package = user("package lib;\n", "Sub");
    for (case, text) in [
        ("direct", &direct),
        ("transitive", &transitive),
        ("same-package", &same_package),
    ] {
        let mut files = vec![
            ("lib/Base.java", base),
            ("lib/Sub.java", plain),
            ("app/Use.java", text.as_str()),
        ];
        if case == "transitive" {
            files.push(("bridge/Facade.java", facade));
        }
        let target = |steps: &[&[(&str, Option<&str>)]]| -> Vec<String> {
            matches_full_build(&files, steps)
                .1
                .into_iter()
                .filter(|e| e.2 == "calls")
                .map(|e| e.1)
                .collect()
        };
        let hide: &[(&str, Option<&str>)] = &[("lib/Sub.java", Some(hiding))];
        let back: &[(&str, Option<&str>)] = &[("lib/Sub.java", Some(plain))];
        assert_eq!(target(&[]), ["lib_base_base_leaf"], "{case}");
        assert_eq!(target(&[hide]), ["lib_sub_sub_leaf"], "{case}");
        assert_eq!(target(&[hide, back]), ["lib_base_base_leaf"], "{case}");
    }
}

const CLS: &str = "class Cls:\n    def m(self):\n        return 1\n";
const USE: &str = "from cls import Cls\n\n\ndef run():\n    return Cls().m()\n";

fn uses(result: &Value) -> BTreeSet<(String, String, String)> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "uses")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                format!("{} {}", e["confidence"], e["confidence_score"]),
            )
        })
        .collect()
}

#[test]
fn a_python_importer_alone_resolves_against_context() {
    let relative = USE.replace("from cls", "from .cls");
    let dotted = USE.replace("from cls", "from pkg.cls");
    for (files, pair) in [
        (
            vec![("cls.py", CLS), ("use.py", USE)],
            ("use_run", "cls_cls"),
        ),
        (
            vec![
                ("pkg/__init__.py", ""),
                ("pkg/cls.py", CLS),
                ("pkg/use.py", &relative),
            ],
            ("pkg_use_run", "pkg_cls_cls"),
        ),
        (
            vec![
                ("pkg/__init__.py", ""),
                ("pkg/cls.py", CLS),
                ("pkg/use.py", &dotted),
            ],
            ("pkg_use_run", "pkg_cls_cls"),
        ),
    ] {
        let corpus = Corpus::new();
        let paths = write_all(&corpus, &files);
        let full = corpus.extract(&paths);
        let expected = BTreeSet::from([(
            pair.0.to_string(),
            pair.1.to_string(),
            "\"INFERRED\" 0.95".to_string(),
        )]);
        assert_eq!(uses(&full), expected);
        let changed = files.last().unwrap().0;
        let context: Vec<Value> = nodes(&full)
            .iter()
            .filter(|n| {
                n["source_file"]
                    .as_str()
                    .is_some_and(|f| !f.is_empty() && f != changed)
            })
            .cloned()
            .collect();
        let alone = extract(
            &paths[paths.len() - 1..],
            &ExtractOptions {
                resolution_context_nodes: context,
                ..corpus.options()
            },
        )
        .unwrap();
        assert_eq!(uses(&alone), expected, "{changed}");
    }
}

#[test]
fn context_only_widens_the_map_of_declared_classes() {
    let hidden = format!("{CLS}\n\nclass _Hidden:\n    pass\n");
    let corpus = Corpus::new();
    let paths = write_all(
        &corpus,
        &[
            ("cls.py", &hidden),
            (
                "other.py",
                "from cls import Cls\n\n\ndef other():\n    return Cls()\n",
            ),
            (
                "use.py",
                "from cls import Cls, _Hidden\n\n\ndef run():\n    return Cls(), _Hidden()\n",
            ),
        ],
    );
    let full = corpus.extract(&paths);
    let context = nodes(&full)
        .iter()
        .filter(|n| n["source_file"] == "cls.py" || n["source_file"] == "other.py")
        .cloned()
        .collect();
    let alone = extract(
        &paths[2..],
        &ExtractOptions {
            resolution_context_nodes: context,
            ..corpus.options()
        },
    )
    .unwrap();
    let pairs: Vec<(String, String)> = uses(&alone).into_iter().map(|(s, t, _)| (s, t)).collect();
    assert_eq!(pairs, [("use_run".to_string(), "cls_cls".to_string())]);
}

#[test]
fn python_uses_match_a_full_build() {
    let touched = format!("{USE}# touched\n");
    let relative = USE.replace("from cls", "from .cls");
    let relative_touched = format!("{relative}# touched\n");
    let package = [
        ("pkg/__init__.py", ""),
        ("pkg/cls.py", CLS),
        ("pkg/use.py", relative.as_str()),
    ];
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a [(&'a str, Option<&'a str>)]);
    let cases: [Case<'_>; 3] = [
        (
            &[("cls.py", CLS), ("use.py", USE)],
            &[("use.py", Some(&touched))],
        ),
        (&[("cls.py", CLS)], &[("use.py", Some(USE))]),
        (&package, &[("pkg/use.py", Some(&relative_touched))]),
    ];
    for (before, step) in cases {
        let (_, edges) = matches_full_build(before, &[step]);
        assert!(edges.iter().any(|e| e.2 == "uses"), "{edges:?}");
    }
}

#[cfg(unix)]
#[test]
fn python_uses_survive_under_a_symlinked_root() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    std::fs::create_dir(base.join("real")).unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(base.join("real"), &link).unwrap();
    let user = USE.replace("from cls", "from .cls");
    apply(
        &link,
        &[
            ("pkg/__init__.py", Some("")),
            ("pkg/cls.py", Some(CLS)),
            ("pkg/use.py", Some(&user)),
        ],
    );
    cli(&link, "extract");
    apply(
        &link,
        &[("pkg/use.py", Some(&format!("{user}# touched\n")))],
    );
    cli(&link, "extract");
    let pairs: Vec<(String, String)> = uses(&graph(&link))
        .into_iter()
        .map(|(s, t, _)| (s, t))
        .collect();
    assert_eq!(
        pairs,
        [("pkg_use_run".to_string(), "pkg_cls_cls".to_string())]
    );
}

#[test]
fn update_retargets_an_unchanged_client_when_an_alias_becomes_a_wrapper_or_back() {
    let alias =
        "from .totals import order_total as calculate_total\n__all__ = [\"calculate_total\"]\n";
    let wrapper = "from .totals import order_total\n__all__ = [\"calculate_total\"]\n\n\ndef calculate_total(subtotal):\n    return order_total(subtotal)\n";
    let files = |initializer: &'static str| {
        [
            (
                "app.py",
                "from billing import calculate_total\n\ndef checkout(subtotal):\n    return calculate_total(subtotal)\n",
            ),
            ("billing/__init__.py", initializer),
            (
                "billing/totals.py",
                "from .discounts import apply_discount\n\ndef order_total(subtotal):\n    return apply_discount(subtotal, 0.1)\n",
            ),
            (
                "billing/discounts.py",
                "def apply_discount(subtotal, rate):\n    return subtotal * (1 - rate)\n",
            ),
        ]
    };
    let (wrapper_id, total_id) = ("billing_init_calculate_total", "billing_totals_order_total");
    for (before, after, target, old) in [
        (alias, wrapper, wrapper_id, total_id),
        (wrapper, alias, total_id, wrapper_id),
    ] {
        let (nodes, edges) =
            matches_full_build(&files(before), &[&[("billing/__init__.py", Some(after))]]);
        let call = |from: &str, to: &str| {
            edges
                .iter()
                .any(|e| (e.0.as_str(), e.1.as_str(), e.2.as_str()) == (from, to, "calls"))
        };
        assert!(call("app_checkout", target), "{target}");
        assert!(!call("app_checkout", old), "{target}");
        assert!(call(total_id, "billing_discounts_apply_discount"));
        assert_eq!(nodes.contains(wrapper_id), after == wrapper);
        assert_eq!(call(wrapper_id, total_id), after == wrapper);
    }
}

fn same(left: &Value, right: &Value) -> bool {
    let digests =
        watch::canonical_graph_digest(left, false) == watch::canonical_graph_digest(right, false);
    assert_eq!(
        digests,
        watch::canonical_graph_key(left, false) == watch::canonical_graph_key(right, false)
    );
    assert_eq!(
        digests,
        watch::canonical_graph_key_owned(left.clone(), false)
            == watch::canonical_graph_key_owned(right.clone(), false)
    );
    digests
}

#[test]
fn graph_comparison_preserves_multiplicity_and_json_types() {
    let (a, b) = (
        json!({"id": "a", "weight": 1}),
        json!({"id": "b", "weight": 2}),
    );
    let reversed = json!({"weight": 1, "id": "a"});
    for key in ["nodes", "links", "edges", "hyperedges"] {
        let original = json!({key: [a, a, b], "built_at_commit": "old"});
        assert!(same(
            &original,
            &json!({key: [b, a, reversed], "directed": false})
        ));
        assert!(!same(&original, &json!({key: [a, b, b]})));
        for weight in [json!(true), json!(1.0), json!("1")] {
            let other = json!({"id": "a", "weight": weight});
            assert!(!same(&original, &json!({key: [a, b, other]})), "{key}");
        }
    }
}

#[test]
fn graph_comparison_keeps_metadata_and_nested_order() {
    for (left, right) in [
        (json!({"nodes": []}), json!({})),
        (json!({"directed": true}), json!({})),
        (json!({"labels": [1, 2]}), json!({"labels": [2, 1]})),
        (
            json!({"edges": [{"path": [1, 2]}]}),
            json!({"edges": [{"path": [2, 1]}]}),
        ),
    ] {
        assert!(!same(&left, &right), "{left} {right}");
    }
}

#[test]
fn an_older_graph_without_hyperedges_matches_an_empty_list() {
    let old = json!({"nodes": [], "edges": []});
    let with = |hyperedges: Value| json!({"nodes": [], "edges": [], "hyperedges": hyperedges});
    assert!(same(&old, &with(json!([]))));
    assert!(same(&with(json!([])), &old));
    assert!(!same(&old, &with(json!([{"nodes": ["a", "b"]}]))));
    assert!(!same(&old, &with(Value::Null)));
}
