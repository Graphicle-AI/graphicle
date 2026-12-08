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

#[test]
fn diag() {
    let worker = ("worker.hpp", "struct Worker { void Work(); };");
    let types = (
        "types.hpp",
        "#include \"worker.hpp\"\nstruct Base { using Alias = Worker; Alias actions; }; struct Derived : Base {};",
    );
    let uses = (
        "use.cpp",
        "#include \"types.hpp\"\nvoid Run(Derived& x) { x.actions.Work(); }",
    );
    let mut out = String::new();
    run(&mut out, "A three files", &[worker, types, uses], false);
    run(&mut out, "A2 three files, use first", &[uses, types, worker], false);
    run(&mut out, "B three files parallel", &[worker, types, uses], true);
    run(
        &mut out,
        "C no alias",
        &[
            worker,
            (
                "types.hpp",
                "#include \"worker.hpp\"\nstruct Base { Worker actions; }; struct Derived : Base {};",
            ),
            uses,
        ],
        false,
    );
    run(
        &mut out,
        "D no base",
        &[
            worker,
            types,
            (
                "use.cpp",
                "#include \"types.hpp\"\nvoid Run(Base& x) { x.actions.Work(); }",
            ),
        ],
        false,
    );
    run(
        &mut out,
        "E two files",
        &[
            (
                "types.hpp",
                "struct Worker { void Work(); };\nstruct Base { using Alias = Worker; Alias actions; }; struct Derived : Base {};",
            ),
            uses,
        ],
        false,
    );
    run(
        &mut out,
        "F direct worker",
        &[
            worker,
            types,
            (
                "use.cpp",
                "#include \"types.hpp\"\nvoid Run(Worker& x) { x.Work(); }",
            ),
        ],
        false,
    );
    panic!("{out}");
}
