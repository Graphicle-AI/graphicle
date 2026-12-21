// Adapted from Graphify 0.9.132 (3f2b537f, #6119), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_py_incremental_shadowing_module.py
//! When a Python package initializer's exports change, an incremental run
//! re-resolves the unchanged clients that import through it (and through a
//! parent package that re-exports it), so the graph matches a full build;
//! a function-local import of a name only a wildcard provides keeps a
//! deferred dependency on the package.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn cli(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

fn graph(project: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
        .unwrap()
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(project: &Path) -> Shape {
    let g = graph(project);
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let nodes = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    let edges = g
        .get("links")
        .or_else(|| g.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    (nodes, edges)
}

fn write(root: &Path, files: &[(String, String)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn set(files: &mut Vec<(String, String)>, rel: &str, text: &str) {
    files.retain(|(r, _)| r != rel);
    files.push((rel.to_string(), text.to_string()));
}

fn append(files: &mut [(String, String)], rel: &str, text: &str) {
    for (r, t) in files.iter_mut() {
        if r == rel {
            t.push_str(text);
        }
    }
}

fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    (dir, base.join("incremental"), base.join("full"))
}

#[test]
fn changed_initializer_refreshes_unchanged_clients() {
    for command in ["extract", "update"] {
        for edit in [
            "switch",
            "add",
            "remove",
            "nested",
            "other-package",
            "cycle",
        ] {
            let package = if edit == "nested" {
                "pkg/backend"
            } else {
                "pkg"
            };
            let init = format!("{package}/__init__.py");
            let mut before: Vec<(String, String)> = vec![
                (
                    format!("{package}/legacy.py"),
                    "def connect(): return 1\n".into(),
                ),
                (
                    format!("{package}/current.py"),
                    "def connect(): return 2\n".into(),
                ),
                (
                    init.clone(),
                    if edit == "add" {
                        ""
                    } else {
                        "from .legacy import connect\n"
                    }
                    .into(),
                ),
                (
                    "client.py".into(),
                    "from pkg import connect\ndef run(): return connect()\n".into(),
                ),
                (
                    "aliased.py".into(),
                    "from pkg import connect as use\ndef run(): return use()\n".into(),
                ),
                (
                    "qualified.py".into(),
                    "import pkg\ndef run(): return pkg.connect()\n".into(),
                ),
            ];
            let mut callers: BTreeSet<&str> = ["client_run", "aliased_run", "qualified_run"].into();
            if edit == "switch" {
                set(
                    &mut before,
                    "local.py",
                    "def run():\n    from pkg import connect\n    return connect()\n",
                );
                set(
                    &mut before,
                    "direct.py",
                    "from pkg.legacy import connect\ndef run(): return connect()\n",
                );
                callers.insert("local_run");
            }
            if edit == "nested" {
                set(
                    &mut before,
                    "pkg/__init__.py",
                    "from .backend import connect\n",
                );
            }
            let mut change: Vec<(String, String)> = vec![(
                init.clone(),
                if edit == "remove" {
                    "# removed\n"
                } else {
                    "from .current import connect\n"
                }
                .into(),
            )];
            if edit == "other-package" {
                set(
                    &mut before,
                    "backend/__init__.py",
                    "from pkg.current import connect\n",
                );
                set(&mut change, &init, "from backend import connect\n");
                set(&mut before, "other/__init__.py", "from .util import ping\n");
                set(&mut before, "other/util.py", "def ping(): return 3\n");
                append(
                    &mut before,
                    "client.py",
                    "from other import ping\ndef check(): return ping()\n",
                );
            }
            if edit == "cycle" {
                append(&mut before, &init, "from other import ping\n");
                append(&mut change, &init, "from other import ping\n");
                set(
                    &mut before,
                    "other/__init__.py",
                    "from pkg import connect\ndef ping(): return 3\n",
                );
                set(
                    &mut before,
                    "through.py",
                    "from other import connect\ndef run(): return connect()\n",
                );
                callers.insert("through_run");
            }
            let (_d, inc, full) = dirs();
            write(&inc, &before);
            cli(&inc, command);
            write(&inc, &change);
            cli(&inc, command);
            let mut merged = before.clone();
            for (rel, text) in &change {
                set(&mut merged, rel, text);
            }
            write(&full, &merged);
            cli(&full, command);
            let expected = shape(&full);
            let target = if edit == "nested" {
                "pkg_backend_current_connect"
            } else {
                "pkg_current_connect"
            };
            let calls = expected
                .1
                .iter()
                .filter(|(s, _, r)| callers.contains(s.as_str()) && r == "calls")
                .map(|(s, t, _)| (s.clone(), t.clone()))
                .collect::<BTreeSet<_>>();
            let want = if edit == "remove" {
                BTreeSet::new()
            } else {
                callers
                    .iter()
                    .map(|s| (s.to_string(), target.to_string()))
                    .collect()
            };
            assert_eq!(calls, want, "{command} {edit}");
            if edit == "other-package" {
                assert!(expected.1.contains(&(
                    "client_check".into(),
                    "other_util_ping".into(),
                    "calls".into()
                )));
            }
            if edit == "switch" {
                assert!(expected.1.contains(&(
                    "direct_run".into(),
                    "pkg_legacy_connect".into(),
                    "calls".into()
                )));
            }
            let got = shape(&inc);
            assert_eq!(
                got.1,
                expected.1,
                "{command} {edit}: only incremental {:?}; only full {:?}",
                got.1.difference(&expected.1).collect::<Vec<_>>(),
                expected.1.difference(&got.1).collect::<Vec<_>>()
            );
            assert_eq!(got.0, expected.0, "{command} {edit}");
        }
    }
}

#[test]
fn local_import_survives_switch_from_wildcard_to_named_export() {
    for command in ["extract", "update"] {
        let mut files: Vec<(String, String)> = [
            ("pkg/__init__.py", "from .legacy import *\n"),
            ("pkg/legacy.py", "def connect(): return 1\n"),
            ("pkg/current.py", "def connect(): return 2\n"),
            ("pkg/init.py", "# The file ID collides with pkg/__init__.py before disambiguation.\n"),
            ("other/__init__.py", "from .extras import *\nfrom .util import ping\n"),
            ("other/util.py", "def ping(): return 3\n"),
            ("other/extras.py", "def pong(): return 4\n"),
            (
                "client.py",
                "from other import ping, pong\ndef run():\n    from pkg import connect\n    return connect() + ping() + pong()\n",
            ),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let (_d, inc, full) = dirs();
        write(&inc, &files);
        // Both fresh ids and the qualified labels a previous run saved.
        for client_edit in [false, true] {
            if client_edit {
                append(&mut files, "client.py", "# client-only edit\n");
                let client = files
                    .iter()
                    .find(|(r, _)| r == "client.py")
                    .unwrap()
                    .clone();
                write(&inc, &[client]);
            }
            cli(&inc, command);
            let g = graph(&inc);
            let package_ids = g["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|n| {
                    n["source_file"]
                        .as_str()
                        .is_some_and(|s| s.replace('\\', "/") == "pkg/__init__.py")
                })
                .map(|n| n["id"].clone())
                .collect::<Vec<_>>();
            assert_eq!(package_ids.len(), 1, "{command} {package_ids:?}");
            let deps = g
                .get("links")
                .or_else(|| g.get("edges"))
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .filter(|e| e["target"] == package_ids[0] && e["relation"] == "imports_from")
                .map(|e| json!([e["source"], e["source_location"], e["deferred"]]))
                .collect::<Vec<_>>();
            assert_eq!(
                deps,
                vec![json!(["client_run", "L3", true])],
                "{command} {client_edit}"
            );
            assert!(shape(&inc).1.contains(&(
                "client_run".into(),
                "other_util_ping".into(),
                "calls".into()
            )));
        }
        let change = vec![(
            "pkg/__init__.py".to_string(),
            "from .current import connect\n".to_string(),
        )];
        write(&inc, &change);
        cli(&inc, command);
        let mut merged = files.clone();
        set(
            &mut merged,
            "pkg/__init__.py",
            "from .current import connect\n",
        );
        write(&full, &merged);
        cli(&full, command);
        let expected = shape(&full);
        assert!(expected.1.contains(&(
            "client_run".into(),
            "pkg_current_connect".into(),
            "calls".into()
        )));
        assert!(expected.1.contains(&(
            "client_run".into(),
            "other_util_ping".into(),
            "calls".into()
        )));
        assert_eq!(shape(&inc), expected, "{command}");
    }
}

#[test]
fn reexport_refresh_stays_in_scope_and_stops_at_clients() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = [
        "pkg/__init__.py",
        "api/__init__.py",
        "client.py",
        "consumer.py",
        "other/__init__.py",
        "other.py",
        "excluded.py",
        "doc.ts",
    ];
    for f in files {
        let p = root.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }
    let nodes = files
        .iter()
        .map(|f| json!({"id": f, "source_file": f}))
        .collect::<Vec<_>>();
    let links = [
        ("api/__init__.py", "pkg/__init__.py"),
        ("pkg/__init__.py", "api/__init__.py"),
        ("client.py", "api/__init__.py"),
        ("consumer.py", "client.py"),
        ("other.py", "other/__init__.py"),
        ("excluded.py", "pkg/__init__.py"),
        ("doc.ts", "pkg/__init__.py"),
        ("absent.py", "pkg/__init__.py"),
    ];
    let edges = links
        .iter()
        .rev()
        .map(|(s, t)| json!({"source": s, "target": t, "source_file": s, "relation": "imports"}))
        .collect::<Vec<_>>();
    let identity = |p: &str| -> Option<String> {
        let path = Path::new(p);
        Some(
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                root.join(path)
            }
            .to_string_lossy()
            .replace('\\', "/"),
        )
    };
    let excluded = root.join("excluded.py");
    let found = graphicle::watch::py_shadowed_importers(
        &[root.join(files[0])],
        &files.iter().map(|f| root.join(f)).collect::<Vec<_>>(),
        &nodes,
        &edges,
        &identity,
        &|p: &Path| p == excluded.as_path(),
    );
    assert_eq!(
        found,
        vec![root.join("api/__init__.py"), root.join("client.py")]
    );
}
