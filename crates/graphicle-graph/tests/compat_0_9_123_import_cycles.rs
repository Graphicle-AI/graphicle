// Adapted from Graphify 0.9.123 (34de0c0a), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_import_cycles_shortest_first.py
//! Import cycles come shortest first, and no cap fills up with longer
//! cycles before a shorter one is reached.
use graphicle::analyze::find_import_cycles;
use graphicle::graph::Graph;
use serde_json::{Value, json};

#[derive(Default)]
struct G {
    nodes: Vec<String>,
    edges: Vec<(String, String)>,
}

impl G {
    fn imp(&mut self, a: &str, b: &str) {
        for name in [a, b] {
            if !self.nodes.iter().any(|n| n == name) {
                self.nodes.push(name.to_string());
            }
        }
        self.edges.push((a.to_string(), b.to_string()));
    }
    fn dense_ring(&mut self) {
        let layers: Vec<Vec<String>> = (0..4)
            .map(|i| (0..4).map(|j| format!("pkg/l{i}_{j}.py")).collect())
            .collect();
        for (i, layer) in layers.iter().enumerate() {
            for a in layer {
                for b in &layers[(i + 1) % 4] {
                    self.imp(a, b);
                }
            }
        }
    }
    fn two_file_cycle(&mut self) {
        self.imp("a.py", "b.py");
        self.imp("b.py", "a.py");
    }
    fn graph(&self) -> Graph {
        let data = json!({
            "directed": true, "multigraph": false, "graph": {},
            "nodes": self.nodes.iter().map(|n| json!({"id": n, "label": n, "source_file": n})).collect::<Vec<_>>(),
            "links": self.edges.iter().map(|(a, b)| json!({"source": a, "target": b, "relation": "imports_from", "source_file": a})).collect::<Vec<_>>(),
        });
        Graph::from_node_link(&data, "links").unwrap()
    }
}

fn cycles(g: &G, max: i64, top: i64) -> Vec<Value> {
    find_import_cycles(&g.graph(), max, top).unwrap()
}

fn lengths(cycles: &[Value]) -> Vec<u64> {
    cycles
        .iter()
        .map(|c| c["length"].as_u64().unwrap())
        .collect()
}

#[test]
fn two_file_cycle_survives_many_longer_cycles() {
    for two_file_first in [true, false] {
        let mut g = G::default();
        if two_file_first {
            g.two_file_cycle();
            g.dense_ring();
        } else {
            g.dense_ring();
            g.two_file_cycle();
        }
        let found = cycles(&g, 5, 20);
        assert_eq!(found[0]["length"], 2);
        assert_eq!(found[0]["cycle"], json!(["a.py", "b.py"]));
        let mut sorted = lengths(&found);
        sorted.sort();
        assert_eq!(lengths(&found), sorted);
    }
}

#[test]
fn two_file_cycles_fill_the_result_before_longer_ones() {
    let mut g = G::default();
    g.dense_ring();
    for i in 0..25 {
        g.imp(&format!("m{i}/a.py"), &format!("m{i}/b.py"));
        g.imp(&format!("m{i}/b.py"), &format!("m{i}/a.py"));
    }
    let found = cycles(&g, 5, 20);
    assert_eq!(found.len(), 20);
    assert!(lengths(&found).iter().all(|l| *l == 2));
}

#[test]
fn max_cycle_length_below_two_reports_no_two_file_cycle() {
    let mut g = G::default();
    g.two_file_cycle();
    assert!(cycles(&g, 1, 20).is_empty());
}

#[test]
fn cap_still_bounds_the_result() {
    let mut g = G::default();
    g.dense_ring();
    let found = cycles(&g, 5, 5);
    assert_eq!(found.len(), 5);
    assert!(lengths(&found).iter().all(|l| *l == 4));
}

#[test]
fn three_file_cycle_survives_many_longer_cycles() {
    let mut g = G::default();
    for (a, b) in [("a.py", "b.py"), ("b.py", "c.py"), ("c.py", "a.py")] {
        g.imp(a, b);
    }
    g.dense_ring();
    assert_eq!(
        cycles(&g, 5, 1)[0]["cycle"],
        json!(["a.py", "b.py", "c.py"])
    );
}

#[test]
fn zero_cap_reports_no_cycle() {
    let mut g = G::default();
    g.two_file_cycle();
    assert!(cycles(&g, 5, 0).is_empty());
}
