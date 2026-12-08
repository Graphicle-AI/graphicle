// Adapted from Graphify 0.9.126 (40d48bc1), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_build.py, tests/test_css_extractor.py,
// tests/test_cycles_cli.py
//! A JS/TS stylesheet import keeps the stylesheet's identity: an indexed CSS
//! file node, or a source-less `ref:stylesheet:<path>` reference, never a
//! same-stem code node.
use graphicle::api::{ExtractOptions, extract};
use graphicle::ids::{STYLESHEET_REFERENCE_PREFIX, normalize_id};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn nodes_by_id(data: &Value) -> BTreeMap<String, Value> {
    data["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

#[test]
fn stylesheet_reference_does_not_bind_to_a_source_node() {
    for writer in ["raw", "clustered"] {
        for directory in ["", "src/"] {
            let reference = format!("{STYLESHEET_REFERENCE_PREFIX}card.css");
            let stem = normalize_id(&reference);
            let collision = format!("{directory}{stem}.ts");
            let mut extraction = json!({
                "nodes": [
                    {"id": "page", "label": "page.ts", "file_type": "code", "source_file": "page.ts"},
                    {"id": normalize_id(&format!("{directory}{stem}")), "label": format!("{stem}.ts"),
                     "file_type": "code", "source_file": collision}
                ],
                "edges": [
                    {"source": "page", "target": reference, "relation": "imports_from",
                     "confidence": "EXTRACTED", "source_file": "page.ts"}
                ]
            });
            let data = if writer == "raw" {
                graphicle::build::finalize_raw_graph_endpoints(&mut extraction);
                extraction
            } else {
                let mut d = graphicle::build::Diagnostics::default();
                graphicle::build::build_from_json(&mut extraction, true, None, &mut d)
                    .unwrap()
                    .to_node_link("edges")
            };
            let edges = data["edges"].as_array().unwrap();
            assert_eq!(edges.len(), 1, "{writer} {directory:?}: {edges:?}");
            assert_eq!(
                edges[0]["target"],
                reference.as_str(),
                "{writer} {directory:?}"
            );
            let nodes = nodes_by_id(&data);
            assert_eq!(
                nodes[&reference]["source_file"], "",
                "{writer} {directory:?}"
            );
            assert_eq!(
                nodes[&reference]["external"], true,
                "{writer} {directory:?}"
            );
        }
    }
}

#[test]
fn named_css_reexport_keeps_only_the_stylesheet_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let script = root.join("card.ts");
    fs::write(
        &script,
        "export { name as styleName } from \"./card.css\";\nexport const name = \"code\";\n",
    )
    .unwrap();
    let stylesheet = root.join("card.css");
    fs::write(&stylesheet, ".name {}\n").unwrap();
    let mut result = extract(
        &[script, stylesheet],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let dependencies: Vec<&Value> = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            matches!(
                e["relation"].as_str(),
                Some("imports" | "imports_from" | "re_exports")
            )
        })
        .collect();
    let mut shape: Vec<(String, String)> = dependencies
        .iter()
        .map(|e| {
            (
                e["relation"].as_str().unwrap().to_string(),
                e["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    shape.sort();
    assert_eq!(
        shape,
        vec![
            ("imports_from".to_string(), "L1".to_string()),
            ("re_exports".to_string(), "L1".to_string())
        ],
        "{dependencies:?}"
    );
    let targets: std::collections::BTreeSet<&str> = dependencies
        .iter()
        .map(|e| e["target"].as_str().unwrap())
        .collect();
    assert_eq!(targets.len(), 1, "{targets:?}");
    let target = targets.into_iter().next().unwrap().to_string();
    let mut d = graphicle::build::Diagnostics::default();
    let graph = graphicle::build::build_from_json(&mut result, false, Some(&root), &mut d).unwrap();
    let data = graph.to_node_link("links");
    let nodes = nodes_by_id(&data);
    assert_eq!(nodes[&target]["external"], true, "{:?}", nodes[&target]);
    assert_eq!(nodes[&target]["source_file"], "", "{:?}", nodes[&target]);
    assert_eq!(
        graphicle::analyze::find_import_cycles(&graph, 5, 20).unwrap(),
        Vec::<Value>::new()
    );
}

fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn cycles_cli_distinguishes_stylesheet_import_from_self_import() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (name, source) in [
        (
            "Card.tsx",
            "import \"./Card.css\";\nexport const Card = () => <div />;\n",
        ),
        ("Card.css", ".card { display: block; }\n"),
        ("Page.tsx", "import \"./Card.css\";\n"),
        (
            "self.ts",
            "import \"./self.ts\";\nexport const value = 1;\n",
        ),
        ("theme/layout/theme.liquid", "{{ content_for_layout }}\n"),
        ("theme/assets/Card.css", ".card {}\n"),
        ("theme/assets/Card.ts", "import \"./Card.css\";\n"),
        ("theme/other/Card.css", ".other {}\n"),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    let target = root.to_str().unwrap();
    let r = run(&["extract", target, "--code-only", "--no-cluster"]);
    assert_eq!(r.exit_code, 0, "{}{}", r.stdout, r.stderr);
    let graph_path = root.join(".graphicle/graph.json");
    let gp = graph_path.to_str().unwrap();
    let r = run(&["cycles", "--graph", gp, "--json"]);
    assert_eq!(r.exit_code, 0, "{}{}", r.stdout, r.stderr);
    let cycles: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        cycles,
        json!([{"cycle": ["self.ts"], "length": 1, "why": "circular dependency"}])
    );

    let graph = read(&graph_path);
    let nodes = nodes_by_id(&graph);
    let edges_key = if graph.get("links").is_some() {
        "links"
    } else {
        "edges"
    };
    let stylesheet_imports: Vec<Value> = graph[edges_key]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "imports_from" && e["source_file"] != "self.ts")
        .cloned()
        .collect();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut provenance: Vec<(String, String, String, String)> = stylesheet_imports
        .iter()
        .map(|e| {
            (
                text(&e["source_file"]),
                text(&nodes[&text(&e["source"])]["source_file"]),
                text(&e["source_location"]),
                text(&nodes[&text(&e["target"])]["source_file"]),
            )
        })
        .collect();
    provenance.sort();
    let row = |a: &str, b: &str, c: &str, d: &str| (a.into(), b.into(), c.into(), d.into());
    assert_eq!(
        provenance,
        vec![
            row("Card.tsx", "Card.tsx", "L1", ""),
            row("Page.tsx", "Page.tsx", "L1", ""),
            row(
                "theme/assets/Card.ts",
                "theme/assets/Card.ts",
                "L1",
                "theme/assets/Card.css"
            ),
        ]
    );
    let plain: std::collections::BTreeSet<String> = stylesheet_imports
        .iter()
        .filter(|e| e["source_file"] == "Card.tsx" || e["source_file"] == "Page.tsx")
        .map(|e| text(&e["target"]))
        .collect();
    assert_eq!(plain.len(), 1, "{plain:?}");
    let stylesheet_target = plain.into_iter().next().unwrap();
    assert_eq!(nodes[&stylesheet_target]["external"], true);
    assert!(!stylesheet_target.contains(target), "{stylesheet_target}");
    assert!(
        stylesheet_imports
            .iter()
            .all(|e| e.get("target_file").is_none()),
        "{stylesheet_imports:?}"
    );
    let theme_target = stylesheet_imports
        .iter()
        .find(|e| e["source_file"] == "theme/assets/Card.ts")
        .map(|e| text(&e["target"]))
        .unwrap();

    // Re-extract only the importer: the unchanged CSS file's qualified label
    // and disambiguated id now come from the stored graph.
    fs::write(
        root.join("theme/assets/Card.ts"),
        "\nimport \"./Card.css\";\n",
    )
    .unwrap();
    let r = run(&["extract", target, "--code-only", "--no-cluster"]);
    assert_eq!(r.exit_code, 0, "{}{}", r.stdout, r.stderr);
    let graph = read(&graph_path);
    let theme_imports: Vec<&Value> = graph[edges_key]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "imports_from" && e["source_file"] == "theme/assets/Card.ts")
        .collect();
    assert_eq!(theme_imports.len(), 1, "{theme_imports:?}");
    assert_eq!(theme_imports[0]["source_location"], "L2");
    assert_eq!(text(&theme_imports[0]["target"]), theme_target);
}
