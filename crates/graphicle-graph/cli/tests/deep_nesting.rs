//! The program extracts a file nested just under the depth limit
//! (`graphicle::extractors::base::MAX_TREE_DEPTH`) without exhausting its
//! stack: sequentially, on the command's own thread, and on the workers of
//! a parallel run, in this debug build too. A file past the limit is
//! skipped with a warning naming it, and the run goes on.
use graphicle::extractors::base::MAX_TREE_DEPTH;
use std::{
    path::Path,
    process::{Command, Output},
};

#[allow(dead_code)]
#[path = "../../tests/support/deep_nesting.rs"]
mod deep;
use deep::{COMPOUND, FAMILIES, nested, steps_within};

/// A code-only `extract` of `project`, with `workers` worker threads.
fn extract(project: &Path, workers: usize) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
        .args(["extract", ".", "--code-only", "--no-cluster"])
        .current_dir(project)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("GRAPHICLE_MAX_WORKERS", workers.to_string())
        .output()
        .unwrap()
}

/// The file names of the deep files written into `dir`, every family's
/// and every compound one's, ten levels under the limit.
fn write_just_under(dir: &Path) -> Vec<&'static str> {
    let mut names = vec![];
    for spec in FAMILIES {
        std::fs::write(dir.join(spec.0), nested(spec, MAX_TREE_DEPTH - 10)).unwrap();
        names.push(spec.0);
    }
    for spec in COMPOUND {
        let steps = steps_within(spec, MAX_TREE_DEPTH - 10);
        std::fs::write(dir.join(spec.0), nested(spec, steps)).unwrap();
        names.push(spec.0);
    }
    names
}

fn ordinary(dir: &Path, count: usize) {
    for k in 0..count {
        std::fs::write(
            dir.join(format!("ok_{k}.py")),
            format!("def fine_{k}():\n    return {k}\n"),
        )
        .unwrap();
    }
}

/// The run succeeded (a stack overflow aborts it), reported no failed
/// source, and the graph has a node from every compound file.
fn extracted(project: &Path, out: &Output, what: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{what}: {:?}\n{stderr}", out.status);
    assert!(
        !stderr.contains("AST extraction incomplete"),
        "{what}: {stderr}"
    );
    let graph = std::fs::read_to_string(project.join(".graphicle/graph.json")).unwrap();
    for spec in COMPOUND {
        assert!(graph.contains(spec.0), "{what}: no node from {}", spec.0);
    }
}

/// One deep file at a time with one ordinary file: a sequential run on the
/// command's thread.
#[test]
fn just_under_the_limit_extracts_sequentially() {
    let all = tempfile::tempdir().unwrap();
    let names = write_just_under(all.path());
    for name in names {
        let project = tempfile::tempdir().unwrap();
        std::fs::copy(all.path().join(name), project.path().join(name)).unwrap();
        ordinary(project.path(), 1);
        let out = extract(project.path(), 4);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{name}: {:?}\n{stderr}", out.status);
        assert!(
            !stderr.contains("AST extraction incomplete"),
            "{name}: {stderr}"
        );
    }
}

/// Every deep file in one run of more than 20 files: the parallel workers.
#[test]
fn just_under_the_limit_extracts_in_parallel() {
    let project = tempfile::tempdir().unwrap();
    let names = write_just_under(project.path());
    ordinary(project.path(), 10);
    assert!(names.len() + 10 >= 20, "a parallel run needs 20 files");
    let out = extract(project.path(), 4);
    extracted(project.path(), &out, "parallel");
}

/// A file past the limit is skipped with a warning that names it; the
/// ordinary file beside it is extracted.
#[test]
fn past_the_limit_is_skipped_with_a_warning() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("deep.py"),
        nested(&FAMILIES[0], MAX_TREE_DEPTH + 50),
    )
    .unwrap();
    ordinary(project.path(), 1);
    let out = extract(project.path(), 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}\n{stderr}", out.status);
    assert!(
        stderr.contains("AST extraction incomplete") && stderr.contains("deep.py"),
        "{stderr}"
    );
    let graph = std::fs::read_to_string(project.path().join(".graphicle/graph.json")).unwrap();
    assert!(graph.contains("fine_0"), "{graph}");
}
