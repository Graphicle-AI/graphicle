// Adapted from Graphify 0.9.129 (1263657e, #5927), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_constructor_receiver_calls.py
//! `Cls().m()` and `mod.Cls().m()` resolve to the method `m` of the class
//! the constructor names, through the same gate as `obj = Cls(); obj.m()`;
//! a parameter, local, module rebinding or function-local import of that
//! name is not the class.
use graphicle::api::{ExtractOptions, extract};
use std::collections::BTreeMap;
use std::fs;

const MOD: &str = "class Cls:\n    def m(self):\n        return 1\n\n    @classmethod\n    def from_url(cls, url):\n        return cls()\n\n\ndef make():\n    return Cls()\n";

fn calls(caller_body: &str) -> Vec<(String, String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let pkg = root.join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("mod.py"), MOD).unwrap();
    fs::write(root.join("caller.py"), caller_body).unwrap();
    let files = vec![
        root.join("caller.py"),
        pkg.join("__init__.py"),
        pkg.join("mod.py"),
    ];
    let r = extract(
        &files,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let label: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let mut out: Vec<(String, String, String)> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && label.get(e["source"].as_str().unwrap_or("")) == Some(&"run()")
                && label
                    .get(e["target"].as_str().unwrap_or(""))
                    .is_some_and(|l| l.starts_with('.'))
        })
        .map(|e| {
            (
                label[e["source"].as_str().unwrap()].to_string(),
                label[e["target"].as_str().unwrap()].to_string(),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn one(target: &str) -> Vec<(String, String, String)> {
    vec![("run()".into(), target.into(), "INFERRED".into())]
}

#[test]
fn a_method_called_on_a_fresh_instance_is_a_call() {
    for body in [
        "from pkg.mod import Cls\n\n\ndef run():\n    return Cls().m()\n",
        "from pkg import mod\n\n\ndef run():\n    return mod.Cls().m()\n",
        "import pkg.mod as m\n\n\ndef run():\n    return m.Cls().m()\n",
    ] {
        assert_eq!(calls(body), one(".m()"), "{body}");
    }
}

#[test]
fn a_fresh_instance_of_a_same_file_class() {
    let body = "class Local:\n    def go(self):\n        return 1\n\n\ndef run():\n    return Local().go()\n";
    assert_eq!(calls(body), one(".go()"));
}

#[test]
fn an_unproven_constructor_receiver_gets_no_edge() {
    for body in [
        // The class is not visible from the caller's file.
        "def run():\n    return Cls().m()\n",
        // A factory function names no class.
        "from pkg.mod import make\n\n\ndef run():\n    return make().m()\n",
        // An alternate constructor names no class either.
        "from pkg.mod import Cls\n\n\ndef run():\n    return Cls.from_url('x').m()\n",
        // The class has no such method.
        "from pkg.mod import Cls\n\n\ndef run():\n    return Cls().missing()\n",
    ] {
        let got: Vec<_> = calls(body)
            .into_iter()
            .filter(|c| c.1 == ".m()" || c.1 == ".missing()")
            .collect();
        assert!(got.is_empty(), "{body}: {got:?}");
    }
}

#[test]
fn a_shadowed_constructor_name_is_not_the_imported_class() {
    for body in [
        "from pkg.mod import Cls\n\n\ndef run(Cls):\n    return Cls().m()\n",
        "from pkg.mod import Cls\n\n\ndef run():\n    Cls = pick()\n    return Cls().m()\n",
        "from pkg.mod import Cls\n\n\ndef run(xs):\n    for Cls in xs:\n        Cls().m()\n",
        "from pkg.mod import Cls\n\n\ndef run(xs):\n    return [Cls().m() for Cls in xs]\n",
        "from pkg.mod import Cls\n\n\ndef run():\n    return lambda Cls: Cls().m()\n",
        "from pkg import mod\n\n\ndef run(mod):\n    return mod.Cls().m()\n",
    ] {
        assert_eq!(calls(body), vec![], "{body}");
    }
}

#[test]
fn a_constructor_name_rebound_by_the_module() {
    for rebind in [
        "Cls = pick()\n",
        "if FLAG:\n    Cls = pick()\n",
        "for Cls in xs:\n    pass\n",
    ] {
        let body =
            format!("from pkg.mod import Cls\n{rebind}\n\ndef run():\n    return Cls().m()\n");
        assert_eq!(calls(&body), vec![], "{rebind}");
    }
}

#[test]
fn a_module_comprehension_target_does_not_rebind_the_class() {
    let body =
        "from pkg.mod import Cls\nys = [Cls for Cls in xs]\n\n\ndef run():\n    return Cls().m()\n";
    assert_eq!(calls(body), one(".m()"));
}

#[test]
fn a_function_local_import_of_another_class() {
    for local in [
        "from ext import Cls",
        "from ext import Other as Cls",
        "from pkg.mod import make as Cls",
        "import ext as Cls",
    ] {
        for nested in [false, true] {
            let func = if nested {
                format!(
                    "def outer():\n    {local}\n    def run():\n        return Cls().m()\n    return run\n"
                )
            } else {
                format!("def run():\n    {local}\n    return Cls().m()\n")
            };
            let body = format!("from pkg.mod import Cls\n\n\n{func}");
            assert_eq!(calls(&body), vec![], "{local} nested={nested}");
        }
    }
}

#[test]
fn a_function_local_import_hides_a_same_file_class() {
    let body = "class Local:\n    def go(self):\n        return 1\n\n\ndef run():\n    from ext import Local\n    return Local().go()\n";
    assert_eq!(calls(body), vec![]);
}

#[test]
fn a_function_local_import_of_a_module_hides_the_module_import() {
    let body =
        "from pkg import mod\n\n\ndef run():\n    import ext as mod\n    return mod.Cls().m()\n";
    assert_eq!(calls(body), vec![]);
}

#[test]
fn a_function_local_import_of_the_class_itself() {
    for module_import in ["", "from pkg.mod import Cls\n\n\n"] {
        let body = format!(
            "{module_import}def run():\n    from pkg.mod import Cls\n    return Cls().m()\n"
        );
        assert_eq!(calls(&body), one(".m()"), "{module_import:?}");
    }
}

#[test]
fn a_constructor_name_captured_from_the_outer_function() {
    for outer in ["def outer(Cls):\n", "def outer():\n    Cls = pick()\n"] {
        let body = format!(
            "from pkg.mod import Cls\n\n\n{outer}    def run():\n        return Cls().m()\n    return run\n"
        );
        assert_eq!(calls(&body), vec![], "{outer}");
    }
}

#[test]
fn a_shadow_in_another_function_does_not_matter() {
    let body = "from pkg.mod import Cls\n\n\ndef other(Cls):\n    return Cls\n\n\ndef run():\n    return Cls().m()\n";
    assert_eq!(calls(body), one(".m()"));
}
