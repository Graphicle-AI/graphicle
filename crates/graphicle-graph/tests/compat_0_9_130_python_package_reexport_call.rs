// Adapted from Graphify 0.9.130 (36aad393, #6030), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_package_reexport_module_call.py
//! `import pkg` + `pkg.Name()` resolves through a re-export in
//! `pkg/__init__.py` to the defining symbol: an `as` alias is the only name
//! bound, a function-local, class-body or `TYPE_CHECKING` import binds
//! nothing, and a later definition or assignment rebinds the name. An
//! incremental rebuild of the caller keeps the call.
use graphicle::api::{ExtractOptions, extract};
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const CORE: &str = "class Engine:\n    pass\n\n\ndef helper():\n    return 1\n";

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn calls(init: &str, main: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files: Vec<(&str, &str)> = vec![
        ("pkg/__init__.py", init),
        ("pkg/core.py", CORE),
        ("main.py", main),
    ];
    files.extend_from_slice(extra);
    let mut paths = vec![];
    for (rel, body) in &files {
        write(&root, rel, body);
        paths.push(root.join(rel));
    }
    paths.sort();
    let r = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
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
                    .is_some_and(|n| n["label"] == "go()")
                && node.contains_key(e["target"].as_str().unwrap_or(""))
        })
        .map(|e| {
            let t = node[e["target"].as_str().unwrap()];
            let file = Path::new(t["source_file"].as_str().unwrap_or(""))
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            (t["label"].as_str().unwrap_or("").to_string(), file)
        })
        .collect();
    out.sort();
    out
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    v.sort();
    v
}

#[test]
fn a_reexported_class_resolves_to_its_definition() {
    let got = calls(
        "from .core import Engine\n",
        "import pkg\n\n\ndef go():\n    return pkg.Engine()\n",
        &[],
    );
    assert_eq!(got, pairs(&[("Engine", "core.py")]));
}

#[test]
fn a_reexported_function_resolves_to_its_definition() {
    let got = calls(
        "from pkg.core import helper\n",
        "import pkg\n\n\ndef go():\n    return pkg.helper()\n",
        &[],
    );
    assert_eq!(got, pairs(&[("helper()", "core.py")]));
}

#[test]
fn a_reexport_chain_resolves_to_the_defining_module() {
    let got = calls(
        "from .inner import deep\n",
        "import pkg\n\n\ndef go():\n    return pkg.deep()\n",
        &[
            ("pkg/inner/__init__.py", "from .impl import deep\n"),
            ("pkg/inner/impl.py", "def deep():\n    return 2\n"),
        ],
    );
    assert_eq!(got, pairs(&[("deep()", "impl.py")]));
}

#[test]
fn an_aliased_reexport_resolves_only_through_its_alias() {
    let init = "from .core import helper as assist\n";
    assert_eq!(
        calls(
            init,
            "import pkg\n\n\ndef go():\n    return pkg.assist()\n",
            &[]
        ),
        pairs(&[("helper()", "core.py")])
    );
    // `helper` is not bound in pkg's namespace: fail closed.
    assert_eq!(
        calls(
            init,
            "import pkg\n\n\ndef go():\n    return pkg.helper()\n",
            &[]
        ),
        vec![]
    );
}

#[test]
fn a_symbol_reexported_under_two_names_resolves_through_both() {
    for init in [
        "from .core import helper\nfrom .core import helper as assist\n",
        "from .core import helper as assist, helper\n",
    ] {
        for name in ["helper", "assist"] {
            let main = format!("import pkg\n\n\ndef go():\n    return pkg.{name}()\n");
            assert_eq!(
                calls(init, &main, &[]),
                pairs(&[("helper()", "core.py")]),
                "{init} {name}"
            );
        }
    }
}

#[test]
fn an_exact_reexport_beats_a_definition_differing_only_in_case() {
    let init = "from .impl import engine\n\n\nclass Engine:\n    pass\n";
    let impl_file = [("pkg/impl.py", "def engine():\n    return 1\n")];
    assert_eq!(
        calls(
            init,
            "import pkg\n\n\ndef go():\n    return pkg.engine()\n",
            &impl_file
        ),
        pairs(&[("engine()", "impl.py")])
    );
    assert_eq!(
        calls(
            init,
            "import pkg\n\n\ndef go():\n    return pkg.Engine()\n",
            &impl_file
        ),
        pairs(&[("Engine", "__init__.py")])
    );
}

#[test]
fn a_name_resolves_to_what_the_package_leaves_it_bound_to() {
    const DEF: &str = "def helper():\n    return 0\n";
    const IMPORT: &str = "from .core import helper\n";
    const TYPING: &str = "from typing import TYPE_CHECKING\n\n";
    let cases: Vec<(String, Vec<&str>)> = vec![
        (format!("{DEF}\n\n{IMPORT}"), vec!["core.py"]),
        (format!("{IMPORT}\n\n{DEF}"), vec!["__init__.py"]),
        // The `except` definition is the fallback for a failed import.
        (
            format!("try:\n    {IMPORT}except ImportError:\n    def helper():\n        return 0\n"),
            vec!["core.py"],
        ),
        (
            format!("{DEF}\n\ntry:\n    {IMPORT}except ImportError:\n    pass\n"),
            vec!["core.py"],
        ),
        (
            format!("try:\n    {IMPORT}except ImportError:\n    helper = None\n"),
            vec!["core.py"],
        ),
        // An assignment rebinds the name too.
        (format!("{IMPORT}\nhelper = print\n"), vec![]),
        (format!("{IMPORT}\nversion, helper = 1, print\n"), vec![]),
        (format!("helper = None\n{IMPORT}"), vec!["core.py"]),
        (format!("{IMPORT}\nhelper: object\n"), vec!["core.py"]),
        // An import for type checkers never runs.
        (format!("{TYPING}if TYPE_CHECKING:\n    {IMPORT}"), vec![]),
        (
            format!("{TYPING}\n{DEF}\n\nif TYPE_CHECKING:\n    {IMPORT}"),
            vec!["__init__.py"],
        ),
        // ...while its `else` branch does.
        (
            format!("{TYPING}if TYPE_CHECKING:\n    helper = None\nelse:\n    {IMPORT}"),
            vec!["core.py"],
        ),
        // A class body is its own namespace.
        (format!("class Box:\n    {IMPORT}"), vec![]),
    ];
    let main = "import pkg\n\n\ndef go():\n    pkg.load()\n    return pkg.helper()\n";
    for (init, expected) in cases {
        let full = format!("{init}\n\ndef load():\n    return 2\n");
        let mut want: Vec<(&str, &str)> = expected.iter().map(|f| ("helper()", *f)).collect();
        want.push(("load()", "__init__.py"));
        assert_eq!(calls(&full, main, &[]), pairs(&want), "{init}");
    }
}

#[test]
fn a_function_local_import_in_init_is_not_a_reexport() {
    let init = "def load():\n    from .core import helper\n    return helper()\n\n\ndef setup():\n    return 1\n";
    let main = "import pkg\n\n\ndef go():\n    pkg.setup()\n    return pkg.helper()\n";
    assert_eq!(calls(init, main, &[]), pairs(&[("setup()", "__init__.py")]));
}

#[test]
fn a_function_defined_in_init_still_resolves() {
    let got = calls(
        "from .core import Engine\n\n\ndef setup():\n    return 1\n",
        "import pkg\n\n\ndef go():\n    return pkg.setup()\n",
        &[],
    );
    assert_eq!(got, pairs(&[("setup()", "__init__.py")]));
}

/// Only main.py changes: the unchanged __init__.py's re-exports come back
/// from graph.json as resolution context, so both incremental paths match a
/// full build.
#[test]
fn an_incremental_rebuild_of_the_caller_keeps_the_reexport_call() {
    for update in ["cli", "watch"] {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().canonicalize().unwrap().join("proj");
        let main = "import pkg\n\n\ndef go():\n    pkg.assist()\n    return pkg.Engine()\n";
        write(
            &project,
            "pkg/__init__.py",
            "from .core import Engine, helper\nfrom .core import helper as assist\n",
        );
        write(&project, "pkg/core.py", CORE);
        write(&project, "main.py", main);
        let graph = project
            .join(graphicle::paths::OUT_DIR.as_str())
            .join("graph.json");
        let calls = || -> Vec<(String, String)> {
            let data: Value = serde_json::from_str(&fs::read_to_string(&graph).unwrap()).unwrap();
            let links = data.get("links").or_else(|| data.get("edges")).unwrap();
            let mut v: Vec<(String, String)> = links
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["relation"] == "calls")
                .map(|e| {
                    (
                        e["source"].as_str().unwrap().to_string(),
                        e["target"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            v.sort();
            v
        };
        let argv: Vec<String> = [
            "extract",
            project.to_str().unwrap(),
            "--code-only",
            "--no-cluster",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let before = graphicle::cli::run(&argv);
        assert_eq!(before.exit_code, 0, "{}{}", before.stdout, before.stderr);
        let full = calls();
        assert_eq!(
            full,
            pairs(&[
                ("main_go", "pkg_core_engine"),
                ("main_go", "pkg_core_helper")
            ]),
            "{update}"
        );
        fs::write(project.join("main.py"), format!("{main}# edited\n")).unwrap();
        if update == "watch" {
            let options = RebuildOptions {
                changed_paths: Some(vec![project.join("main.py")]),
                no_cluster: true,
                acquire_lock: false,
                ..Default::default()
            };
            let result = watch::rebuild(&project, &options).unwrap();
            assert!(result.success, "{:?}", result.messages);
        } else {
            let after = graphicle::cli::run(&argv);
            assert_eq!(after.exit_code, 0, "{}{}", after.stdout, after.stderr);
        }
        assert_eq!(calls(), full, "{update}");
    }
}

/// Graphicle only: a receiver a parameter shadows, or a name two imports
/// bind, is not the package, so no re-export edge is made for it (upstream
/// binds both).
#[test]
fn a_shadowed_or_rebound_receiver_is_not_the_package() {
    for main in [
        "import pkg\n\n\ndef go(pkg):\n    return pkg.Engine()\n",
        "import pkg\nimport other as pkg\n\n\ndef go():\n    return pkg.Engine()\n",
        "import pkg as p\nimport other as p\n\n\ndef go():\n    return p.Engine()\n",
    ] {
        let got = calls(
            "from .core import Engine\n",
            main,
            &[("other.py", "def helper():\n    return 2\n")],
        );
        assert_eq!(got, pairs(&[]), "{main}");
    }
}
