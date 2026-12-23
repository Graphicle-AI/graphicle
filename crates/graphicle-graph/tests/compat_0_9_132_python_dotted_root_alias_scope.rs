// Adapted from Graphify 0.9.132 (0c7a6734, #6168), Apache-2.0; see
// NOTICE.md.
//! `import x.y as pkg` blocks a dotted `pkg.mod.f()` only in its own file:
//! the same alias in the files sorted before and after it changes nothing.
mod compat132;
use compat132::*;

#[test]
fn root_alias_counts_only_in_the_calling_file() {
    let alias = "import x.y as pkg\nimport x.y as other\n\ndef h():\n    return pkg.f()\n";
    let dotted = "import pkg.mod\n\ndef h():\n    return pkg.mod.f()\n";
    let both = "import pkg.mod\nimport x.y as pkg\n\ndef h():\n    return pkg.mod.f()\n";
    let c = Corpus::new();
    let mut paths = c.write_all(&[
        ("a.py", alias),
        ("b.py", dotted),
        ("c.py", both),
        ("d.py", alias),
        ("e.py", dotted),
        ("pkg/__init__.py", ""),
        ("pkg/mod.py", "def f():\n    return 1\n"),
        ("x/__init__.py", ""),
        ("x/y.py", "def f():\n    return 3\n"),
    ]);
    paths.sort();
    let calls = id_pairs(&c.extract(&paths), "calls");
    let callers = calls
        .iter()
        .filter(|(_, target)| target == "pkg_mod_f")
        .map(|(source, _)| source.as_str())
        .collect::<Vec<_>>();
    assert_eq!(callers, ["b_h", "e_h"], "{calls:?}");
}
