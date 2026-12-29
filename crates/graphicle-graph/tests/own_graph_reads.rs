//! What reads a graph.json reads one the engine wrote itself at any size: the
//! reader's own limit is not below the size cap's answer
//! (`own_graph_cap.rs`), and the refusal of a large graph from elsewhere
//! stays.
use graphicle::security::{MAX_GRAPH_FILE_BYTES, note_written_graph};
use std::{fs, path::Path};

fn set(key: &str, value: Option<&std::ffi::OsStr>) {
    // SAFETY: this test binary runs one test, and no other thread reads the
    // environment while it changes.
    unsafe {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

/// What each reader says of the graph at `graph`.
fn answers(graph: &Path) -> [String; 3] {
    let run = graphicle::cli::run(
        &["export", "graphml", "--graph", graph.to_str().unwrap()].map(str::to_owned),
    );
    [
        graphicle::serve::load_graph(graph)
            .err()
            .unwrap()
            .to_string(),
        graphicle::terse::load_graph(graph).err().unwrap(),
        run.stderr,
    ]
}

#[test]
fn a_large_graph_the_engine_wrote_is_read_to_its_end() {
    let home = tempfile::tempdir().unwrap();
    set("HOME", Some(home.path().as_os_str()));
    set("GRAPHICLE_MAX_GRAPH_BYTES", None);
    let project = tempfile::tempdir().unwrap();
    let out = project.path().canonicalize().unwrap().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let graph = out.join("graph.json");
    // A whole graph, then zeros up to the size (a sparse file): a reader that
    // takes the file complains of what follows the graph, not of the size.
    fs::write(&graph, r#"{"nodes":[],"links":[]}"#).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&graph)
        .unwrap()
        .set_len(MAX_GRAPH_FILE_BYTES + 1)
        .unwrap();
    for answer in answers(&graph) {
        assert!(answer.contains("exceeds"), "{answer}");
    }
    note_written_graph(&graph);
    for answer in answers(&graph) {
        assert!(answer.contains("trailing characters"), "{answer}");
    }
}
