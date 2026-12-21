// Adapted from Graphify 0.9.132 (75c78171, #6079), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_package_reexport_module_call.py,
// tests/test_type_only_import_cycles.py
//! Every module-level rebinding of a name `pkg/__init__.py` re-exports
//! counts (imports, `for`, `with`, `except`, `del`, `:=`, `+=`, `match`
//! captures, `type` aliases), except one in the import's own `except`
//! fallback, under `TYPE_CHECKING`, or an import in another branch of the
//! same `if` or `match`. `if TYPE_CHECKING and X:` never runs either.
mod compat132;
use compat132::*;
use serde_json::Value;
use std::path::Path;

const CORE: &str = "class Engine:\n    pass\n\n\ndef helper():\n    return 1\n";
const ALT: &str = "def helper():\n    return 3\n";
const IMPORT: &str = "from .core import helper\n";
const TYPING: &str = "from typing import TYPE_CHECKING\n\n";

fn go_calls(init: &str, main: &str) -> Vec<(String, String)> {
    let c = Corpus::new();
    let result = c.run(&[
        ("pkg/__init__.py", init),
        ("pkg/core.py", CORE),
        ("pkg/alt.py", ALT),
        ("main.py", main),
    ]);
    let mut out = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && label_of(&result, e["source"].as_str().unwrap()) == "go()"
        })
        .filter_map(|e| {
            let t = nodes(&result).iter().find(|n| n["id"] == e["target"])?;
            let file = Path::new(t["source_file"].as_str().unwrap_or(""))
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            Some((t["label"].as_str().unwrap_or("").to_string(), file))
        })
        .collect::<Vec<_>>();
    out.sort();
    out
}

#[test]
fn a_name_resolves_to_what_the_package_leaves_it_bound_to() {
    let cases: Vec<(String, Vec<&str>)> = vec![
        // Every other module-level binding rebinds the name too...
        (format!("{IMPORT}import json as helper\n"), vec![]),
        (format!("{IMPORT}from . import alt as helper\n"), vec![]),
        (format!("{IMPORT}for helper in []:\n    pass\n"), vec![]),
        (format!("{IMPORT}with open(__file__) as helper:\n    pass\n"), vec![]),
        (format!("{IMPORT}try:\n    pass\nexcept Exception as helper:\n    pass\n"), vec![]),
        (format!("{IMPORT}del helper\n"), vec![]),
        (format!("{IMPORT}if (helper := None):\n    pass\n"), vec![]),
        (format!("{IMPORT}names = [(helper := v) for v in []]\n"), vec![]),
        (format!("{IMPORT}helper += 1\n"), vec![]),
        (format!("{IMPORT}first, *helper = [1, 2]\n"), vec![]),
        (format!("{IMPORT}match 1:\n    case helper:\n        pass\n"), vec![]),
        (format!("{IMPORT}match 1:\n    case [first, *helper]:\n        pass\n"), vec![]),
        (format!("{IMPORT}match 1:\n    case {{'k': helper}}:\n        pass\n"), vec![]),
        (format!("{IMPORT}match 1:\n    case Box(size=helper):\n        pass\n"), vec![]),
        (format!("{IMPORT}match 1:\n    case 1 as helper:\n        pass\n"), vec![]),
        // ...and a later import of it is what the package leaves bound.
        (format!("{IMPORT}from .alt import helper\n"), vec!["alt.py"]),
        // Not a module-level binding.
        (format!("{IMPORT}names = [helper for helper in []]\n"), vec!["core.py"]),
        (format!("{IMPORT}f = lambda: (helper := 1)\n"), vec!["core.py"]),
        (format!("{IMPORT}def setup():\n    helper = 1\n    return helper\n"), vec!["core.py"]),
        (format!("{IMPORT}class Box:\n    helper = None\n"), vec!["core.py"]),
        (
            format!("{TYPING}{IMPORT}if TYPE_CHECKING:\n    from .alt import helper\n"),
            vec!["core.py"],
        ),
        (format!("{IMPORT}import os.helper\n"), vec!["core.py"]),
        // A class name, a dotted value and `_` capture nothing.
        (format!("{IMPORT}match 1:\n    case helper():\n        pass\n"), vec!["core.py"]),
        (format!("{IMPORT}match 1:\n    case Color.helper | _:\n        pass\n"), vec!["core.py"]),
        // An import in the `except` clause is the fallback for the one in `try`.
        (
            format!("try:\n    {IMPORT}except ImportError:\n    from .alt import helper\n"),
            vec!["core.py"],
        ),
        // Only one branch of an `if` or `match` runs: both stay candidates.
        (
            format!("import sys\nif sys.platform == 'win32':\n    {IMPORT}else:\n    from .alt import helper\n"),
            vec![],
        ),
        (
            format!("import sys\nif sys.platform == 'win32':\n    {IMPORT}elif sys.platform == 'darwin':\n    from .alt import helper\n"),
            vec![],
        ),
        (
            format!("import sys\nmatch sys.platform:\n    case 'win32':\n        {IMPORT}    case _:\n        from .alt import helper\n"),
            vec![],
        ),
        (
            "import os\nif os.environ.get('PURE'):\n    from .alt import helper\nelse:\n    try:\n        from ._speedups import helper\n    except ImportError:\n        from .alt import helper\n".to_string(),
            vec!["alt.py"],
        ),
        (
            format!("import sys\nif sys.platform == 'win32':\n    {IMPORT}from .alt import helper\n"),
            vec!["alt.py"],
        ),
        (
            format!("for _ in []:\n    {IMPORT}else:\n    from .alt import helper\n"),
            vec!["alt.py"],
        ),
        // A guard that `and`s TYPE_CHECKING never runs; one that `or`s it can.
        (format!("{TYPING}DEBUG = True\nif TYPE_CHECKING and DEBUG:\n    {IMPORT}"), vec![]),
        (format!("{TYPING}DEBUG = True\nif TYPE_CHECKING or DEBUG:\n    {IMPORT}"), vec!["core.py"]),
    ];
    let main = "import pkg\n\n\ndef go():\n    pkg.load()\n    return pkg.helper()\n";
    for (init, expected) in cases {
        let full = format!("{init}\n\ndef load():\n    return 2\n");
        let mut want: Vec<(String, String)> = expected
            .iter()
            .map(|f| ("helper()".to_string(), f.to_string()))
            .collect();
        want.push(("load()".into(), "__init__.py".into()));
        want.sort();
        assert_eq!(go_calls(&full, main), want, "{init}");
    }
}

#[test]
fn a_type_alias_rebinds_a_reexport() {
    for alias in ["type helper = list\n", "type helper[T] = list[T]\n"] {
        let init = format!("{IMPORT}{alias}");
        assert_eq!(
            go_calls(
                &init,
                "import pkg\n\n\ndef go():\n    return pkg.helper()\n"
            ),
            vec![("helper".to_string(), "__init__.py".to_string())],
            "{alias}"
        );
    }
}

fn stamped_lines(result: &Value, file: &str) -> Vec<(u64, bool)> {
    let mut out = edges(result)
        .iter()
        .filter(|e| {
            matches!(e["relation"].as_str(), Some("imports" | "imports_from"))
                && e["source_file"].as_str().is_some_and(|s| s.ends_with(file))
        })
        .map(|e| {
            (
                e["source_location"]
                    .as_str()
                    .unwrap_or("L0")
                    .trim_start_matches('L')
                    .parse::<u64>()
                    .unwrap_or(0),
                e["type_only"] == true,
            )
        })
        .collect::<Vec<_>>();
    out.sort();
    out.dedup();
    out
}

#[test]
fn python_imports_under_an_and_guard_are_stamped_an_or_guard_is_not() {
    let c = Corpus::new();
    let result = c.run(&[
        ("pkg/__init__.py", ""),
        ("pkg/models.py", "class Item:\n    pass\n"),
        (
            "pkg/service.py",
            "import sys\nfrom typing import TYPE_CHECKING\n\nif sys.platform and (TYPE_CHECKING):\n    from pkg.models import Item as Both\nif TYPE_CHECKING or sys:\n    from pkg.models import Item as Either\n",
        ),
    ]);
    let stamped = stamped_lines(&result, "service.py");
    assert!(stamped.contains(&(5, true)), "{stamped:?}");
    assert!(stamped.contains(&(7, false)), "{stamped:?}");
}
