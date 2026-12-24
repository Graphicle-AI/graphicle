//! No single file ends the process that syncs and links it: files nested
//! thousands of levels deep in every language and format, chains of files
//! that name each other, samples cut anywhere and samples with random edits
//! go through all that `sync` and the link job do with a file (structure,
//! passages, relations, the code graph, identities, imports between
//! projects), from a thread with Rust's default stack, as the server's
//! worker threads have. Each case runs in a child process
//! (graphicle-graph/tests/support/deep_files.rs).

// The library named first is linked last: with this one here the engine's
// grammars are the ones that run, as in the program (crates/graphicle/src/lib.rs).
extern crate graphicle_memory as _;

use graphicle::build::{BuildOptions, Diagnostics, build_owned};
use graphicle::extract::ExtractOptions;
use graphicle::graph::Graph;
use graphicle_memory::graph::cross_repo_imports::{
    ExportIndex, PackageManifest, exports, link, sources_below,
};
use graphicle_memory::graph::identity::{IdentityOptions, annotate};
use serde_json::{Map, Value, json};
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../graphicle-graph/tests/support/deep_files.rs"]
mod deep_files;
use deep_files::{
    Case, chains, child, class_chains, corpus, cut_samples, dotted_tables, long_blocks, nested,
    pieces, random, survivors,
};

fn sync_case(case: &Case) {
    let files = (case.files)();
    // The structure analysis and the passages of each file, as a sync stores
    // them, and the relations between the files, as a question reads them.
    let mut analyses = Map::new();
    let mut documents = Vec::new();
    for (path, text) in &files {
        let analysis =
            graphicle_memory::dispatch(json!({"operation":"analyze","path":path,"content":text}))
                .unwrap_or_else(|error| graphicle_memory::structure::skipped(&error.to_string()));
        assert!(
            !analysis["issues"]
                .to_string()
                .contains("Native operation failed"),
            "{path}: the analysis panicked"
        );
        analyses.insert(path.clone(), analysis);
        documents.push(json!({"id":path,"title":path,"content":text,
            "sha256":graphicle_memory::text::sha256(text.as_bytes())}));
        graphicle_memory::text::count(text);
    }
    graphicle_memory::structure::graph(&Value::Object(analyses)).unwrap();
    graphicle_memory::dispatch(
        json!({"operation":"chunks","documents":documents,"scope":case.name,
        "max_passages":20000,"characters":4000,"tokens":1000}),
    )
    .unwrap();
    // The project's code graph with its identities.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, text)| {
            let path = root.join(name);
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect();
    let (extraction, _) = graphicle::incremental::extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            use_cache: false,
            receiver_resolution: true,
            test_identities: true,
            ..Default::default()
        },
        None,
        "test",
    )
    .unwrap();
    let mut graph = build_owned(
        vec![extraction],
        &BuildOptions {
            directed: true,
            root: Some(root.clone()),
            multigraph: true,
            ..Default::default()
        },
        &mut Diagnostics::default(),
        None,
    )
    .unwrap();
    annotate(
        &mut graph,
        &IdentityOptions {
            repo: "r".into(),
            root: Some(root.clone()),
            strip_prefix: Some(root.to_string_lossy().into_owned()),
            sources: Default::default(),
        },
    )
    .unwrap();
    // Its imports, linked against another project's exports.
    let manifests: Vec<_> = files
        .iter()
        .filter(|(name, _)| PackageManifest::recognised(name))
        .map(|(name, text)| PackageManifest::new(name.as_str(), text.as_str()))
        .collect();
    exports(&graph, "r", Some("e"), &manifests);
    let other = other_project();
    let sources = sources_below(&root);
    link(
        &graph,
        "r",
        Some("e"),
        &manifests,
        std::slice::from_ref(&other),
        &sources,
    );
    // The same with an import of each file that surely leaves the project.
    let importing = importing(&files);
    link(&importing, "r", Some("e"), &manifests, &[other], &sources);
}

/// A graph in which every file imports the packages of [`other_project`].
fn importing(files: &[(String, String)]) -> Graph {
    let mut nodes = Vec::new();
    let mut links = Vec::new();
    for package in ["ref_react", "pkg", "go_pkg_example_com_x"] {
        nodes.push(
            json!({"id":package,"label":package.trim_start_matches("ref_"),"file_type":"concept",
            "type":"external","external":true,"source_file":""}),
        );
    }
    for (name, _) in files {
        nodes.push(json!({"id":name,"label":name,"source_file":name,"relpath":name}));
        for package in ["ref_react", "pkg", "go_pkg_example_com_x"] {
            links.push(json!({"source":name,"target":package,"relation":"imports_from"}));
        }
    }
    Graph::from_node_link(
        &json!({"directed":true,"multigraph":false,"graph":{},"nodes":nodes,"links":links}),
        "links",
    )
    .unwrap()
}

fn other_project() -> ExportIndex {
    serde_json::from_value(json!({"repo":"other","packages":[
        {"ecosystem":"node","name":"react","version":"18.2.0","root":"","manifest":"package.json","import_roots":["react"]},
        {"ecosystem":"python","name":"pkg","version":"1.4.0","root":"","manifest":"pyproject.toml","import_roots":["pkg"]},
        {"ecosystem":"go","name":"example.com/x","root":"","manifest":"go.mod","import_roots":["example.com/x"]}],
        "modules":{"react":{"module_path":"react","node_id":"index","relpath":"index.js","derivation":"main",
            "symbols":{"useState":{"name":"useState","node_id":"s","kind":"function","relpath":"index.js"}}}}}))
    .unwrap()
}

fn deep_cases() -> Vec<Case> {
    let mut cases = chains(20_000);
    cases.extend(class_chains(300));
    cases.extend(dotted_tables());
    cases.extend(nested(&[780, 20_000]));
    cases.extend(cut_samples(4));
    cases
}

#[test]
fn deep_cases_child() {
    child(&deep_cases(), sync_case);
}

#[test]
fn a_deeply_nested_file_does_not_end_the_process_that_syncs_it() {
    let failed = survivors("deep_cases_child", &deep_cases(), Duration::from_secs(60));
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The cases of a long search: `GRAPHICLE_SEARCH_SEED`, `GRAPHICLE_SEARCH_COUNT`.
fn search_cases() -> Vec<Case> {
    let number = |name: &str, or: u64| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(or)
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cases = nested(&[100, 260, 700, 3_000, 100_000]);
    cases.extend(chains(60_000));
    for n in [500, 1_000, 2_000, 4_000] {
        cases.extend(class_chains(n));
    }
    cases.extend(long_blocks(300, 5_000));
    cases.extend(pieces(20_000, true));
    cases.extend(pieces(20_000, false));
    cases.extend(cut_samples(60));
    cases.extend(random(
        number("GRAPHICLE_SEARCH_SEED", 1),
        number("GRAPHICLE_SEARCH_COUNT", 2_000),
        corpus(&root, 2_000),
    ));
    cases
}

#[test]
#[ignore = "part of the long search"]
fn search_cases_child() {
    child(&search_cases(), sync_case);
}

#[test]
#[ignore = "a long search, run by hand"]
fn a_long_search_finds_no_file_that_ends_the_sync() {
    let failed = survivors(
        "search_cases_child",
        &search_cases(),
        Duration::from_secs(120),
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
