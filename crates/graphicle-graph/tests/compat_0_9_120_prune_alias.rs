// Adapted from Graphify 0.9.120 (b6b0b197), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_prune_source_aliases.py
//! Excluding a symlink inside the corpus prunes only that entry, not the
//! file it points at, and the other way round (#5273).
#![cfg(unix)]
use graphicle::build::{Diagnostics, MergeOptions, build_merge, merge_raw_extraction};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

fn stored(root: &Path) -> std::path::PathBuf {
    let mut nodes = vec![];
    let mut edges = vec![];
    let mut hyperedges = vec![];
    for (sf, stem) in [("b.py", "b"), ("link.py", "link")] {
        for i in 0..3 {
            nodes.push(
                json!({"id": format!("{stem}_{i}"), "label": format!("{stem} {i}"),
                "source_file": sf, "file_type": "code", "_origin": "ast"}),
            );
        }
        edges.push(
            json!({"source": format!("{stem}_0"), "target": format!("{stem}_1"),
            "source_file": sf, "relation": "calls", "confidence": "EXTRACTED"}),
        );
        hyperedges.push(json!({"id": stem, "source_file": sf,
            "nodes": (0..3).map(|i| format!("{stem}_{i}")).collect::<Vec<_>>()}));
    }
    let path = root.join("graphify-out").join("graph.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"nodes": nodes, "edges": edges, "hyperedges": hyperedges}).to_string(),
    )
    .unwrap();
    path
}

fn files(records: &[Value]) -> BTreeSet<String> {
    records
        .iter()
        .map(|r| r["source_file"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn prune_only_the_named_corpus_path() {
    for raw in [true, false] {
        for absolute in [true, false] {
            for deleted in [true, false] {
                for pruned in ["link.py", "b.py"] {
                    let dir = tempfile::tempdir().unwrap();
                    let root = dir.path().to_path_buf();
                    std::fs::write(root.join("b.py"), "def beta(): pass\n").unwrap();
                    std::os::unix::fs::symlink("b.py", root.join("link.py")).unwrap();
                    if deleted {
                        std::fs::remove_file(root.join(pruned)).unwrap();
                    }
                    let kept = if pruned == "link.py" {
                        "b.py"
                    } else {
                        "link.py"
                    };
                    let graph_path = stored(&root);
                    let source = if absolute {
                        root.join(pruned).to_string_lossy().into_owned()
                    } else {
                        pruned.to_string()
                    };
                    let case = format!("raw={raw} absolute={absolute} deleted={deleted} {pruned}");
                    let (nodes, edges, hyper) = if raw {
                        let mut merged = json!({"nodes": [], "edges": []});
                        merge_raw_extraction(
                            &mut merged,
                            &graph_path,
                            &[source],
                            Some(&root),
                            None,
                        )
                        .unwrap();
                        let list = |k: &str| merged[k].as_array().cloned().unwrap_or_default();
                        (list("nodes"), list("edges"), list("hyperedges"))
                    } else {
                        let graph = build_merge(
                            &[],
                            &MergeOptions {
                                graph_path: Some(graph_path),
                                prune_sources: vec![source],
                                root: Some(root.clone()),
                                dedup: false,
                                ..Default::default()
                            },
                            &mut Diagnostics::default(),
                            None,
                        )
                        .unwrap();
                        let nodes = graph
                            .nodes()
                            .iter()
                            .map(|n| Value::Object(n.attributes.to_map()))
                            .collect::<Vec<_>>();
                        let edges = graph
                            .iter_edges()
                            .map(|(_, _, e)| Value::Object(e.attributes.to_map()))
                            .collect::<Vec<_>>();
                        let hyper = graph.attributes()["hyperedges"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        (nodes, edges, hyper)
                    };
                    let want = BTreeSet::from([kept.to_string()]);
                    assert_eq!(files(&nodes), want, "nodes {case}");
                    assert_eq!(files(&edges), want, "edges {case}");
                    assert_eq!(files(&hyper), want, "hyperedges {case}");
                }
            }
        }
    }
}
