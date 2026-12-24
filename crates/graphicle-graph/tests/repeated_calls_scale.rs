//! A function that calls one method thousands of times (a generated table, a
//! long list of registrations) keeps every call site, in time that grows
//! with their number and not with its square or cube.
mod compat132;
use compat132::{Corpus, edges};
use graphicle::build::{Diagnostics, build_from_json, edge_data};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[test]
fn thousands_of_calls_of_one_method_keep_their_sites() {
    const CALLS: usize = 3_000;
    let corpus = Corpus::new();
    let b = corpus.write("b.py", "class C:\n    def m(self):\n        pass\n");
    let a = corpus.write(
        "a.py",
        &format!(
            "from b import C\n\ndef f():\n    c = C()\n{}",
            "    c.m()\n".repeat(CALLS)
        ),
    );
    let start = Instant::now();
    let result = corpus.extract(&[a, b]);
    let took = start.elapsed();
    let call = edges(&result)
        .iter()
        .find(|e| {
            e["relation"] == "calls" && e["target"].as_str().is_some_and(|t| t.ends_with("_c_m"))
        })
        .unwrap();
    let lines: BTreeSet<&str> = std::iter::once(&call["source_location"])
        .chain(
            call["also_seen"]
                .as_array()
                .unwrap()
                .iter()
                .map(|site| &site["source_location"]),
        )
        .map(|line| line.as_str().unwrap())
        .collect();
    assert_eq!(lines.len(), CALLS);
    // Folded one at a time this took minutes; the bound is generous for a
    // slow machine and an unoptimized build.
    assert!(took < Duration::from_secs(60), "{took:?}");
}

/// The same inside one file, where each call is an edge of its own until the
/// graph is built.
#[test]
fn thousands_of_calls_inside_one_file_keep_their_sites() {
    const CALLS: usize = 4_000;
    let corpus = Corpus::new();
    let a = corpus.write(
        "a.py",
        &format!(
            "def g():\n    pass\n\ndef h():\n    pass\n\ndef f():\n{}",
            "    g()\n    h()\n".repeat(CALLS / 2)
        ),
    );
    let mut result = corpus.extract(&[a]);
    let start = Instant::now();
    let graph = build_from_json(&mut result, true, None, &mut Diagnostics::default()).unwrap();
    let took = start.elapsed();
    println!("{CALLS} calls inside one file: {took:?}");
    for target in ["a_g", "a_h"] {
        let call = edge_data(&graph, &json!("a_f"), &json!(target)).unwrap();
        let sites = call.get("also_seen").unwrap().as_array().unwrap().len();
        assert_eq!(sites, CALLS / 2 - 1, "{target}");
    }
    assert!(took < Duration::from_secs(60), "{took:?}");
}
