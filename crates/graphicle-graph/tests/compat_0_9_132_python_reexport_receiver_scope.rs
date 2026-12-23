// Adapted from Graphify 0.9.132 (75c78171, #6079), Apache-2.0; see
// NOTICE.md.
//! `pkg.helper()` through a re-export in `pkg/__init__.py` resolves as
//! upstream resolves it in a file with a star import, a `global` statement,
//! `setattr`, a `match`, a second plain import of the package or an optional
//! import, and when the package comes from `from app import pkg`.
//! Graphicle's own guard drops only a receiver the function itself binds.
mod compat132;
use compat132::*;

fn calls(main: &str) -> bool {
    let c = Corpus::new();
    let mut paths = c.write_all(&[
        ("pkg/__init__.py", "from .core import helper\n"),
        ("pkg/core.py", "def helper():\n    return 1\n"),
        ("star.py", "def unrelated():\n    return 2\n"),
        ("app/__init__.py", ""),
        ("app/sub/__init__.py", "from pkg.core import helper\n"),
        ("main.py", main),
    ]);
    paths.sort();
    id_pairs(&c.extract(&paths), "calls").contains(&("main_go".into(), "pkg_core_helper".into()))
}

#[test]
fn an_unprovable_binding_elsewhere_keeps_the_reexport_call() {
    for (case, main) in [
        (
            "plain",
            "import pkg\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "star import",
            "from star import *\nimport pkg\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "aliased beside a star import",
            "from star import *\nimport pkg as p\n\ndef go():\n    return p.helper()\n",
        ),
        (
            "global statement",
            "import pkg\nn = 0\n\ndef bump():\n    global n\n    n += 1\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "setattr",
            "import pkg\n\ndef put(o):\n    setattr(o, 'a', 1)\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "match",
            "import pkg\n\ndef go(q):\n    match q:\n        case 1:\n            pass\n    return pkg.helper()\n",
        ),
        (
            "imported twice",
            "import pkg\nimport pkg.core\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "optional import",
            "try:\n    import pkg\nexcept ImportError:\n    pkg = None\n\ndef go():\n    return pkg.helper()\n",
        ),
        (
            "package named by a from-import",
            "from app import sub\n\ndef go():\n    return sub.helper()\n",
        ),
        (
            "package named by an aliased from-import",
            "from app import sub as s\n\ndef go():\n    return s.helper()\n",
        ),
        (
            "attribute of the package set",
            "import pkg\n\ndef go():\n    pkg.debug = True\n    return pkg.helper()\n",
        ),
    ] {
        assert!(calls(main), "{case}");
    }
}

/// An inner function's own `import pkg` is the package, whatever the outer
/// function calls `pkg`; without that import the outer parameter counts.
#[test]
fn an_inner_functions_import_hides_an_outer_parameter() {
    let reached = |inner: &str| {
        let c = Corpus::new();
        let mut paths = c.write_all(&[
            ("pkg/__init__.py", "from .core import helper\n"),
            ("pkg/core.py", "def helper():\n    return 1\n"),
            (
                "main.py",
                &format!(
                    "import pkg\n\ndef outer(pkg):\n    def go():\n{inner}        return pkg.helper()\n    return go()\n"
                ),
            ),
        ]);
        paths.sort();
        id_pairs(&c.extract(&paths), "calls")
            .iter()
            .any(|(_, target)| target == "pkg_core_helper")
    };
    assert!(reached("        import pkg\n"));
    assert!(!reached(""));
}

#[test]
fn a_receiver_the_function_binds_is_not_the_package() {
    for (case, main) in [
        (
            "parameter",
            "import pkg\n\ndef go(pkg):\n    return pkg.helper()\n",
        ),
        (
            "assignment",
            "import pkg\n\ndef go():\n    pkg = object()\n    return pkg.helper()\n",
        ),
        (
            "loop target",
            "import pkg\n\ndef go(xs):\n    for pkg in xs:\n        pkg.helper()\n",
        ),
        (
            "with target",
            "import pkg\n\ndef go(cm):\n    with cm() as pkg:\n        pkg.helper()\n",
        ),
    ] {
        assert!(!calls(main), "{case}");
    }
}
