//! `retrieve` reads what `section`, `def` and `callers` read: files of the
//! project, whatever root or path the output folder names, without the files
//! the scan leaves out as holding secrets, and with secrets redacted.
use serde_json::json;
use std::{fs, path::Path};

/// A project with a graph of `files` (one node on line 1 of each) and a root
/// marker, and what `retrieve` answers about them.
fn retrieve(project: &Path, marker: &Path, files: &[&str]) -> String {
    let out = project.join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join(".graphicle_root"), marker.display().to_string()).unwrap();
    let nodes = files
        .iter()
        .enumerate()
        .map(|(i, file)| {
            json!({"id": format!("n{i}"), "label": format!("session{i}"), "file_type": "code",
                "source_file": file, "source_location": "L1"})
        })
        .collect::<Vec<_>>();
    fs::write(
        out.join("graph.json"),
        json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": []})
            .to_string(),
    )
    .unwrap();
    let answer = graphicle::cli::run(&[
        "retrieve".to_string(),
        "session".to_string(),
        "--graph".to_string(),
        out.join("graph.json").display().to_string(),
    ]);
    assert_eq!(answer.exit_code, 0, "{}{}", answer.stdout, answer.stderr);
    answer.stdout
}

#[test]
fn a_shipped_marker_or_path_does_not_leave_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let base = graphicle::extractors::resolution::resolved(dir.path());
    let project = base.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("app.py"), "session = 'inside'\n").unwrap();
    let outside = base.join("outside.txt");
    fs::write(&outside, "session = 'elsewhere'\n").unwrap();
    let named = outside.display().to_string();
    for marker in [&project, &base] {
        let text = retrieve(&project, marker, &["app.py", &named, "../outside.txt"]);
        assert!(text.contains("inside"), "{text}");
        assert!(!text.contains("elsewhere"), "{text}");
    }
    // A marker for a folder of the project still narrows the root.
    fs::create_dir(project.join("sub")).unwrap();
    fs::write(project.join("sub/b.py"), "session = 'below'\n").unwrap();
    let text = retrieve(&project, &project.join("sub"), &["b.py"]);
    assert!(text.contains("below"), "{text}");
}

#[test]
fn secret_files_are_not_read_and_secrets_are_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let project = graphicle::extractors::resolution::resolved(dir.path());
    fs::write(project.join(".env"), "session_password=hunter2\n").unwrap();
    let key = "A".repeat(64);
    // The first node starts below the key's own first line.
    fs::write(
        project.join("app.py"),
        format!(
            "session = 1  # {}{}\nK = '''-----BEGIN RSA PRIVATE KEY-----\n{key}\n-----END RSA PRIVATE KEY-----'''\nlast = 2\n",
            "ghp_", "0123456789abcdefghijklmnopqrstuvwxyz"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(".env", project.join("notes.md")).unwrap();
    let files: &[&str] = if cfg!(unix) {
        &[".env", "app.py", "notes.md"]
    } else {
        &[".env", "app.py"]
    };
    let text = retrieve(&project, &project, files);
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("ghp_"), "{text}");
    assert!(!text.contains(&key), "{text}");
    assert!(text.contains("session = 1"), "{text}");
    assert!(text.contains("last = 2"), "{text}");
}

/// The lines below a private key keep their numbers.
#[test]
fn a_private_key_does_not_move_the_lines_below_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = graphicle::extractors::resolution::resolved(dir.path());
    let key = format!("{}\n", "A".repeat(64)).repeat(5);
    fs::write(
        project.join("app.py"),
        format!(
            "K = '''-----BEGIN RSA PRIVATE KEY-----\n{key}-----END RSA PRIVATE KEY-----'''\nsession = 'below'\n"
        ),
    )
    .unwrap();
    let out = project.join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    fs::write(
        out.join("graph.json"),
        json!({"directed": false, "multigraph": false, "graph": {}, "links": [], "nodes": [
            {"id": "s", "label": "session", "file_type": "code", "source_file": "app.py", "source_location": "L8"}
        ]})
        .to_string(),
    )
    .unwrap();
    let graph = out.join("graph.json").display().to_string();
    let args = ["retrieve", "session", "--graph", &graph].map(String::from);
    let answer = graphicle::cli::run(&args);
    assert!(
        answer.stdout.contains("session = 'below'"),
        "{}",
        answer.stdout
    );
    assert!(!answer.stdout.contains("AAAA"), "{}", answer.stdout);
}

/// A graph that lies in no output folder of the usual name takes a marker
/// beside it only for a folder near it: its own, one below it, or one beside
/// it in the folder that holds both, never one above.
#[test]
fn a_marker_beside_a_graph_elsewhere_names_a_folder_near_it() {
    let dir = tempfile::tempdir().unwrap();
    let base = graphicle::extractors::resolution::resolved(dir.path());
    let project = base.join("project");
    let examples = project.join("examples");
    for folder in [&examples, &project.join("src"), &examples.join("sub")] {
        fs::create_dir_all(folder).unwrap();
    }
    let root = |folder: &Path, marker: &Path| {
        fs::write(folder.join(".graphicle_root"), marker.display().to_string()).unwrap();
        graphicle::sections::section_root(&folder.join("graph.json"))
    };
    for near in [
        &examples,
        &examples.join("sub"),
        &project,
        &project.join("src"),
    ] {
        assert_eq!(&root(&examples, near), near);
    }
    for far in [&base, base.parent().unwrap(), Path::new("/")] {
        assert_eq!(root(&examples, far), examples);
    }
    // A graph at the top of a checkout: what lies beside it is another
    // project.
    fs::create_dir(base.join("other")).unwrap();
    assert_eq!(root(&project, &base.join("other")), base.join("other"));
    fs::create_dir(project.join(".git")).unwrap();
    assert_eq!(root(&project, &base.join("other")), project);
    assert_eq!(root(&project, &project.join("src")), project.join("src"));
}
