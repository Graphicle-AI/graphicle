// Adapted from Graphify 0.9.129 (d980b173, #5894), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_package_init_module_call.py
//! `import pkg` + `pkg.func()` resolves to a function defined in
//! `pkg/__init__.py`: a package's module name is its directory's. Only a
//! plain, unaliased, undotted import binds it; `__init__` is no module name.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;

fn calls(files: &[(&str, &str)], caller: &str) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (rel, body) in files {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    paths.sort();
    let r = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let node: BTreeMap<&str, &Value> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap_or(""), n))
        .collect();
    let mut out: Vec<(String, String)> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && node
                    .get(e["source"].as_str().unwrap_or(""))
                    .is_some_and(|n| n["label"] == caller)
                && node.contains_key(e["target"].as_str().unwrap_or(""))
        })
        .map(|e| {
            let t = node[e["target"].as_str().unwrap()];
            let sf = t["source_file"].as_str().unwrap_or("").replace('\\', "/");
            let parent = sf.rsplit('/').nth(1).unwrap_or("").to_string();
            (t["label"].as_str().unwrap_or("").to_string(), parent)
        })
        .collect();
    out.sort();
    out
}

const PKG: (&str, &str) = ("pkg/__init__.py", "def setup():\n    return 1\n");

fn pair(label: &str, dir: &str) -> (String, String) {
    (label.into(), dir.into())
}

#[test]
fn a_function_in_a_package_init_resolves_through_the_package_name() {
    let files = [
        PKG,
        (
            "main.py",
            "import pkg\n\n\ndef go():\n    return pkg.setup()\n",
        ),
    ];
    assert_eq!(calls(&files, "go()"), vec![pair("setup()", "pkg")]);
}

#[test]
fn the_aliased_import_still_resolves() {
    let files = [
        PKG,
        (
            "main.py",
            "import pkg as p\n\n\ndef go():\n    return p.setup()\n",
        ),
    ];
    assert_eq!(calls(&files, "go()"), vec![pair("setup()", "pkg")]);
}

#[test]
fn two_imported_packages_each_resolve_to_their_own_init() {
    let files = [
        ("a/__init__.py", "def setup():\n    return 1\n"),
        ("b/__init__.py", "def setup():\n    return 2\n"),
        (
            "main.py",
            "import a\nimport b\n\n\ndef go():\n    a.setup()\n    return b.setup()\n",
        ),
    ];
    assert_eq!(
        calls(&files, "go()"),
        vec![pair("setup()", "a"), pair("setup()", "b")]
    );
}

/// `from tests.mail import x` binds `x`, not `mail`: only `core.mail` is
/// `mail`.
#[test]
fn a_from_import_of_a_same_named_package_does_not_make_the_call_ambiguous() {
    let files = [
        ("core/__init__.py", ""),
        (
            "core/mail/__init__.py",
            "def get_connection():\n    return 1\n",
        ),
        ("tests/__init__.py", ""),
        ("tests/mail/__init__.py", "def helper():\n    return 2\n"),
        (
            "tests/mail/tests.py",
            "from core import mail\nfrom tests.mail import helper\n\n\ndef go():\n    helper()\n    return mail.get_connection()\n",
        ),
    ];
    let got = calls(&files, "go()");
    assert!(got.contains(&pair("get_connection()", "mail")), "{got:?}");
}

/// `import pkg.sub` binds `pkg`, not `sub`.
#[test]
fn a_dotted_import_does_not_bind_the_subpackage_name() {
    let files = [
        PKG,
        ("pkg/sub/__init__.py", "def configure():\n    return 2\n"),
        (
            "main.py",
            "import pkg.sub\n\n\ndef go(sub):\n    return sub.configure()\n",
        ),
    ];
    assert_eq!(calls(&files, "go()"), vec![]);
}

/// `init` is a local, not a module.
#[test]
fn a_receiver_named_init_does_not_bind_to_an_imported_package() {
    let files = [
        PKG,
        (
            "main.py",
            "import pkg\n\n\ndef go(init):\n    return init.setup()\n",
        ),
    ];
    assert_eq!(calls(&files, "go()"), vec![]);
}
