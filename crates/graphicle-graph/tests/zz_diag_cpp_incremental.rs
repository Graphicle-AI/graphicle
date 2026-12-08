//! Temporary diagnostics for compat_0_9_106_cpp_incremental.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::fmt::Write as _;
use std::fs;

fn dump(out: &mut String, title: &str, result: &Value) {
    let _ = writeln!(out, "=== {title}");
    let nodes = result["nodes"].as_array().cloned().unwrap_or_default();
    let label = |id: &str| {
        nodes
            .iter()
            .find(|n| n["id"] == id)
            .map(|n| n["label"].to_string())
            .unwrap_or_else(|| format!("?{id}"))
    };
    for n in &nodes {
        let keys = n
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with("_cpp") || k.as_str() == "metadata")
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>();
        let _ = writeln!(
            out,
            "N {} {} {} {}",
            n["id"],
            n["label"],
            n["source_file"],
            keys.join(" ")
        );
    }
    for e in result["edges"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "E {} {} -> {} {} {} {}",
            e["relation"],
            label(e["source"].as_str().unwrap_or("")),
            label(e["target"].as_str().unwrap_or("")),
            e["confidence"],
            e["source_location"],
            e["target"]
        );
    }
    for r in result["raw_calls"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "R {r}");
    }
}

#[allow(dead_code)]
fn run(out: &mut String, title: &str, files: &[(&str, &str)], parallel: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (name, text) in files {
        let p = root.join(name);
        fs::write(&p, text).unwrap();
        paths.push(p);
    }
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel,
            ..Default::default()
        },
    )
    .unwrap();
    dump(out, title, &result);
}

fn write_corpus(root: &std::path::Path) {
    fs::write(root.join("worker.hpp"), "struct Worker { void Work(); };").unwrap();
    fs::write(
        root.join("types.hpp"),
        "#include \"worker.hpp\"\nstruct Base { using Alias = Worker; Alias actions; }; struct Derived : Base {};",
    )
    .unwrap();
    fs::write(
        root.join("use.cpp"),
        "#include \"types.hpp\"\nvoid Run(Derived& x) { x.actions.Work(); }",
    )
    .unwrap();
}

#[test]
fn diag() {
    let mut out = String::new();
    // CLI full build.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_corpus(&root);
    let res = graphicle::cli::run(
        &["extract", root.to_str().unwrap(), "--code-only"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
    );
    let _ = writeln!(
        out,
        "CLI exit {} stdout {} stderr {}",
        res.exit_code, res.stdout, res.stderr
    );
    let graph: Value = serde_json::from_str(
        &fs::read_to_string(root.join(".graphicle/graph.json")).unwrap_or_default(),
    )
    .unwrap_or(Value::Null);
    let mut g = graph.clone();
    if g.get("edges").is_none() {
        g["edges"] = graph["links"].clone();
    }
    dump(&mut out, "CLI graph", &g);
    let mut listing = vec![];
    for entry in walk(&root) {
        listing.push(entry);
    }
    let _ = writeln!(out, "FILES {listing:?}");
    // api extract with the CLI's cache root and default parallelism.
    let dir2 = tempfile::tempdir().unwrap();
    let root2 = dir2.path().canonicalize().unwrap();
    write_corpus(&root2);
    let paths = ["worker.hpp", "types.hpp", "use.cpp"].map(|n| root2.join(n));
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root2.clone()),
            cache_root: Some(root2.join(".graphicle")),
            ..Default::default()
        },
    )
    .unwrap();
    dump(&mut out, "api default options", &result);
    panic!("{out}");
}

fn walk(root: &std::path::Path) -> Vec<String> {
    let mut found = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                found.push(p.strip_prefix(root).unwrap().to_string_lossy().to_string());
            }
        }
    }
    found.sort();
    found
}
