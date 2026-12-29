//! A new graph.json has the mode of any new file: others of the machine may
//! read it as the umask says.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn a_first_build_writes_a_graph_with_the_mode_of_a_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("a.py"), "def f():\n    return 1\n").unwrap();
    let args = ["update", root.to_str().unwrap()].map(str::to_owned);
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    let mode = |name: &str| {
        let meta = fs::metadata(root.join(name)).unwrap();
        meta.permissions().mode() & 0o777
    };
    assert_eq!(mode(".graphicle/graph.json"), mode("a.py"));
}
