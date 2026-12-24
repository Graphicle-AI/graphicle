//! No single file ends a run or the program: files nested thousands of
//! levels deep in every language and format, chains of declarations and
//! files that name each other, samples cut anywhere, and samples with random
//! edits go through the extraction the `graphicle` program runs, from a
//! thread with Rust's default stack. Each case runs in a child process
//! (support/deep_files.rs), since what is looked for ends a process.
use graphicle::build::{BuildOptions, Diagnostics, build_owned};
use graphicle::extract::ExtractOptions;
use std::time::Duration;

#[allow(dead_code)]
#[path = "support/deep_files.rs"]
mod deep_files;
use deep_files::{
    Case, chains, child, class_chains, corpus, cut_samples, dotted_tables, long_blocks, nested,
    pieces, random, survivors,
};

/// What a sync does with a project's files: extraction with every pass the
/// server asks for, and the build of the graph.
fn extract_case(case: &Case, precise: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = Vec::new();
    for (name, text) in (case.files)() {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        files.push(path);
    }
    let beside = root.join("beside.py");
    std::fs::write(&beside, "def fine():\n    return 1\n").unwrap();
    files.push(beside);
    let (extraction, _) = graphicle::incremental::extract(
        &files,
        &ExtractOptions {
            root: Some(root.clone()),
            use_cache: false,
            receiver_resolution: true,
            test_identities: true,
            precise,
            ..Default::default()
        },
        None,
        "test",
    )
    .unwrap();
    let nodes = extraction["nodes"].as_array().unwrap();
    assert!(
        nodes.iter().any(|node| node["label"] == "fine()"),
        "the file beside it was not extracted"
    );
    build_owned(
        vec![extraction],
        &BuildOptions {
            directed: true,
            root: Some(root),
            multigraph: true,
            ..Default::default()
        },
        &mut Diagnostics::default(),
        None,
    )
    .unwrap();
}

/// The deep and the cut files of the ordinary test run.
fn deep_cases() -> Vec<Case> {
    let mut cases = chains(20_000);
    cases.extend(class_chains(300));
    cases.extend(dotted_tables());
    cases.extend(nested(&[190, 380, 780, 20_000]));
    cases.extend(cut_samples(4));
    cases
}

#[test]
fn deep_cases_child() {
    child(&deep_cases(), |case| extract_case(case, true));
}

#[test]
fn a_deeply_nested_file_ends_neither_the_run_nor_the_program() {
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
    let mut cases = nested(&[100, 260, 700, 799, 3_000, 100_000]);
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
    child(&search_cases(), |case| extract_case(case, true));
}

#[test]
#[ignore = "a long search, run by hand"]
fn a_long_search_finds_no_file_that_ends_the_program() {
    let failed = survivors(
        "search_cases_child",
        &search_cases(),
        Duration::from_secs(120),
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
