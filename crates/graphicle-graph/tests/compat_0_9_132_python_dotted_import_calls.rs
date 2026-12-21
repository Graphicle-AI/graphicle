// Adapted from Graphify 0.9.132 (0c7a6734, #6168), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_dotted_import_calls.py
//! `import pkg.mod` then `pkg.mod.f()` resolves to `pkg/mod.py::f`; a root
//! name a parameter, local, alias or `from` import rebinds, a submodule not
//! imported, or a call result in the chain resolves nothing.
mod compat132;
use compat132::*;
use std::collections::BTreeSet;

const PACKAGE: &[(&str, &str)] = &[
    ("pkg/__init__.py", ""),
    (
        "pkg/mod.py",
        "def f():\n    return 1\n\n\nclass K:\n    pass\n",
    ),
    ("pkg/other.py", "def f():\n    return 2\n"),
    ("x/__init__.py", ""),
    ("x/y.py", "def f():\n    return 3\n"),
    ("z.py", "def g():\n    return 4\n"),
];

const CONTROL: &str = "\n\nimport z\n\n\ndef ctrl():\n    return z.g()\n";

fn calls(caller: &str) -> BTreeSet<(String, String)> {
    let c = Corpus::new();
    let mut files = PACKAGE.to_vec();
    files.push(("c.py", caller));
    let mut paths = c.write_all(&files);
    paths.sort();
    id_pairs(&c.extract(&paths), "calls")
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn dotted_module_path_call_resolves() {
    let c = calls("import pkg.mod\n\ndef h():\n    return pkg.mod.f()\n");
    assert!(c.contains(&pair("c_h", "pkg_mod_f")), "{c:?}");
}

#[test]
fn dotted_module_path_constructor_resolves() {
    let c = calls("import pkg.mod\n\ndef h():\n    return pkg.mod.K()\n");
    assert!(c.contains(&pair("c_h", "pkg_mod_k")), "{c:?}");
}

#[test]
fn three_level_dotted_path_resolves() {
    let c = Corpus::new();
    let mut paths = c.write_all(&[
        ("a/__init__.py", ""),
        ("a/b/__init__.py", ""),
        ("a/b/c.py", "def f():\n    return 1\n"),
        ("u.py", "import a.b.c\n\ndef h():\n    return a.b.c.f()\n"),
    ]);
    paths.sort();
    let calls = id_pairs(&c.extract(&paths), "calls");
    assert!(calls.contains(&pair("u_h", "a_b_c_f")), "{calls:?}");
}

#[test]
fn two_dotted_imports_of_one_package_both_resolve() {
    let c =
        calls("import pkg.mod\nimport pkg.other\n\ndef h():\n    pkg.mod.f()\n    pkg.other.f()\n");
    assert!(c.contains(&pair("c_h", "pkg_mod_f")), "{c:?}");
    assert!(c.contains(&pair("c_h", "pkg_other_f")), "{c:?}");
}

#[test]
fn dotted_call_fails_closed_without_a_clean_binding() {
    for caller in [
        "import pkg.mod as m\n\ndef h():\n    return pkg.mod.f()\n",
        "import pkg.mod\n\ndef h(pkg):\n    return pkg.mod.f()\n",
        "import pkg.mod\n\ndef h():\n    pkg = object()\n    return pkg.mod.f()\n",
        "import pkg.mod\nimport x.y as pkg\n\ndef h():\n    return pkg.mod.f()\n",
        "import pkg.mod\nfrom q import pkg\n\ndef h():\n    return pkg.mod.f()\n",
        "import pkg.other\n\ndef h():\n    return pkg.mod.f()\n",
        "import pkg.mod\n\ndef h():\n    return pkg.mod.get().f()\n",
    ] {
        let c = calls(&format!("{caller}{CONTROL}"));
        assert!(
            c.contains(&pair("c_ctrl", "z_g")),
            "control: {caller} {c:?}"
        );
        assert!(
            !c.iter()
                .any(|(s, t)| s == "c_h" && (t.starts_with("pkg_") || t.starts_with("x_"))),
            "{caller} {c:?}"
        );
    }
}
