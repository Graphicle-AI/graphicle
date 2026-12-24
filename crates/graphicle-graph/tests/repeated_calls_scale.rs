//! A function that calls one method thousands of times (a generated table, a
//! long list of registrations) keeps every call site, in time that grows
//! with their number and not with its square or cube.
mod compat132;
use compat132::{Corpus, edges};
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

#[test]
fn thousands_of_calls_inside_one_file_keep_their_sites() {
    const CALLS: usize = 6_000;
    let corpus = Corpus::new();
    let a = corpus.write(
        "a.py",
        &format!(
            "def g():\n    pass\n\ndef f():\n{}",
            "    g()\n".repeat(CALLS)
        ),
    );
    let start = Instant::now();
    let result = corpus.extract(&[a]);
    let took = start.elapsed();
    let calls: Vec<_> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["target"] == "a_g")
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["also_seen"].as_array().unwrap().len(), CALLS - 1);
    assert!(took < Duration::from_secs(60), "{took:?}");
}
