// Adapted from Graphify 0.9.127 (12de6569, #5787), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_export.py, tests/test_cli_export.py,
// tests/test_hooks.py
//! graph.html hyperedge hulls: a Hulls checkbox (only when the graph has
//! hyperedges), hidden at first from 500 hyperedges on, `--no-hulls` and
//! the project setting `viz_hulls` to start them hidden, and hull opacity
//! scaled down as hyperedges grow.
use graphicle::build::Diagnostics;
use graphicle::cluster::Communities;
use graphicle::exporters::html::{HtmlOptions, hyperedge_script_with, to_html};
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn graph(hyperedges: Option<Value>) -> Graph {
    let mut nodes = vec![];
    let mut links = vec![];
    for cid in 0..3 {
        for i in 0..2 {
            nodes.push(
                json!({"id": format!("n{cid}_{i}"), "label": format!("n{cid}_{i}"),
                              "file_type": "code"}),
            );
        }
        links.push(
            json!({"source": format!("n{cid}_0"), "target": format!("n{cid}_1"),
                          "relation": "calls", "confidence": "EXTRACTED"}),
        );
    }
    links.push(json!({"source": "n0_0", "target": "n1_0", "relation": "imports", "confidence": "EXTRACTED"}));
    links.push(json!({"source": "n1_0", "target": "n2_0", "relation": "imports", "confidence": "EXTRACTED"}));
    let mut g = Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap();
    if let Some(h) = hyperedges {
        g.attributes_mut()["hyperedges"] = h;
    }
    g
}

fn communities() -> Communities {
    (0..3)
        .map(|cid| {
            (
                cid,
                vec![json!(format!("n{cid}_0")), json!(format!("n{cid}_1"))],
            )
        })
        .collect()
}

fn page(g: &Graph, path: &Path, show_hulls: Option<bool>, node_limit: Option<i64>) -> String {
    let mut d = Diagnostics::default();
    let options = HtmlOptions {
        show_hulls,
        node_limit,
        ..Default::default()
    };
    assert!(to_html(g, &communities(), path, &options, &mut d).unwrap());
    fs::read_to_string(path).unwrap()
}

#[test]
fn to_html_hull_controls_threshold_and_aggregated_view() {
    let dir = tempfile::tempdir().unwrap();
    // No hyperedges: no #hulls-cb.
    let none = page(&graph(None), &dir.path().join("no_he.html"), None, None);
    assert!(!none.contains("id=\"hulls-cb\""));

    // Below the threshold: checked by default; show_hulls false overrides it.
    let few: Vec<Value> = (0..5)
        .map(|i| json!({"id": format!("he{i}"), "label": format!("h{i}"), "nodes": ["n0_0", "n1_0"]}))
        .collect();
    let g = graph(Some(json!(few)));
    let html = page(&g, &dir.path().join("few.html"), None, None);
    assert!(html.contains("id=\"hulls-cb\" checked"));
    assert!(html.contains("let showHulls = true;"));
    let off = page(&g, &dir.path().join("few_off.html"), Some(false), None);
    assert!(off.contains("id=\"hulls-cb\" onchange="));
    assert!(off.contains("let showHulls = false;"));

    // At or above the threshold, in the aggregated view: hidden by default.
    let dense: Vec<Value> = (0..505)
        .map(|i| json!({"id": format!("he{i}"), "label": format!("h{i}"), "nodes": ["n0_0", "n1_0", "n2_0"]}))
        .collect();
    let html = page(
        &graph(Some(json!(dense))),
        &dir.path().join("agg_dense.html"),
        None,
        Some(4),
    );
    assert!(html.contains("id=\"hulls-cb\" onchange="));
    assert!(html.contains("let showHulls = false;"));
}

/// Upstream runs the script under node with a stub canvas; here the script
/// text is checked for the toggle, the early return and the alpha rule.
#[test]
fn hyperedge_script_toggle_and_alpha_scaling() {
    let hidden = hyperedge_script_with("[]", false);
    assert!(hidden.contains("let showHulls = false;"));
    assert!(hidden.contains("function toggleHulls(visible)"));
    assert!(hidden.contains("network.redraw();"));
    assert!(hidden.contains("if (!showHulls || !hyperedges.length) return;"));
    assert!(hidden.contains("Math.max(0.01, Math.min(0.12, 6 / hyperedges.length))"));
    assert!(hidden.contains("ctx.globalAlpha = hullAlpha;"));
    assert!(hyperedge_script_with("[]", true).contains("let showHulls = true;"));
}

#[test]
fn rcfile_viz_hulls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let rc = root.join(graphicle::rcfile::RC_FILENAME);
    fs::write(&rc, "viz_hulls=false\n").unwrap();
    assert_eq!(
        graphicle::rcfile::load_rc_file(root).unwrap().viz_hulls,
        Some(false)
    );
    fs::write(&rc, "viz_hulls=true\n").unwrap();
    assert_eq!(
        graphicle::rcfile::load_rc_file(root).unwrap().viz_hulls,
        Some(true)
    );
    fs::write(&rc, "viz_hulls=maybe\n").unwrap();
    let error = graphicle::rcfile::load_rc_file(root)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Invalid viz_hulls"), "{error}");
}

#[test]
fn export_html_no_hulls_and_rcfile_viz_hulls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let out = root.join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let node =
        |id: &str| json!({"id": id, "label": id, "file_type": "code", "source_file": "a.py"});
    let data = json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [node("a"), node("b"), node("c")],
        "links": [{"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED"}],
        "hyperedges": [{"id": "he1", "label": "flow", "nodes": ["a", "b", "c"]}]
    });
    let graph = out.join("graph.json");
    fs::write(&graph, data.to_string()).unwrap();
    let run = |extra: &[&str]| {
        let mut args = vec!["export".to_string(), "html".into(), "--graph".into()];
        args.push(graph.to_string_lossy().into_owned());
        args.extend(extra.iter().map(|s| s.to_string()));
        let r = graphicle::cli::run(&args);
        assert_eq!(r.exit_code, 0, "{}", r.stderr);
        fs::read_to_string(out.join("graph.html")).unwrap()
    };
    let flagged = run(&["--no-hulls"]);
    assert!(flagged.contains("let showHulls = false;"));
    assert!(flagged.contains("id=\"hulls-cb\" onchange="));
    fs::write(
        root.join(graphicle::rcfile::RC_FILENAME),
        "viz_hulls=false\n",
    )
    .unwrap();
    let configured = run(&[]);
    assert!(configured.contains("let showHulls = false;"));
    assert!(configured.contains("id=\"hulls-cb\" onchange="));
    fs::remove_file(root.join(graphicle::rcfile::RC_FILENAME)).unwrap();
    let default = run(&[]);
    assert!(default.contains("let showHulls = true;"));
    assert!(default.contains("id=\"hulls-cb\" checked"));
}
