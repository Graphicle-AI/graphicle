// Adapted from Graphify 0.9.133 (430fbd1f, #6220; c6efb867, #6197; d4dd193a,
// #6169), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_symbol_resolution.py,
// tests/test_python_from_import_submodule.py,
// tests/test_python_receiver_shadows_import.py
//! Python: every call site of an imported alias is kept, `from pkg import
//! mod` reaches the submodule, and a parameter or local named like an
//! imported module or class is a value, not that module or class.
mod compat133;
use compat133::*;
use graphicle::symbol_resolution::resolve_python_import_guided_calls;
use serde_json::{Value, json};
use std::path::PathBuf;

fn guided(corpus: &Corpus, lines: &[&str], known: &[Value]) -> Vec<(String, String, String)> {
    let api = corpus.write("pkg/api.py", "def leaf(value):\n    return value\n");
    let caller = corpus.write(
        "pkg/t.py",
        "from pkg.api import leaf as subject\n\ndef test_leaf():\n    subject(1)\n    return subject(2)\n",
    );
    let raw: Vec<Value> = lines
        .iter()
        .map(|line| {
            json!({"caller_nid": "pkg_t_test_leaf", "callee": "subject", "is_member_call": false,
                   "source_file": caller, "source_location": line})
        })
        .collect();
    let nodes = [
        json!({"id": "pkg_t_test_leaf", "label": "test_leaf()", "file_type": "code", "source_file": caller}),
        json!({"id": "pkg_api_leaf", "label": "leaf()", "file_type": "code", "source_file": api}),
    ];
    let paths: Vec<PathBuf> = vec![api.clone(), caller.clone()];
    resolve_python_import_guided_calls(
        &[json!({"raw_calls": []}), json!({"raw_calls": raw})],
        &paths,
        &nodes,
        known,
    )
    .iter()
    .map(|e| {
        assert_eq!(e["relation"], "calls");
        (
            e["source"].as_str().unwrap().to_string(),
            e["target"].as_str().unwrap().to_string(),
            e["source_location"].as_str().unwrap().to_string(),
        )
    })
    .collect()
}

fn at(lines: &[&str]) -> Vec<(String, String, String)> {
    lines
        .iter()
        .map(|line| {
            (
                "pkg_t_test_leaf".to_string(),
                "pkg_api_leaf".to_string(),
                line.to_string(),
            )
        })
        .collect()
}

#[test]
fn import_guided_calls_preserve_distinct_call_sites() {
    let corpus = Corpus::new();
    let known = |line: Value| {
        let mut edge =
            json!({"source": "pkg_t_test_leaf", "target": "pkg_api_leaf", "relation": "calls"});
        if line != json!("absent") {
            edge["source_location"] = line;
        }
        edge
    };
    assert_eq!(guided(&corpus, &["L4", "L5", "L4"], &[]), at(&["L4", "L5"]));
    let both = [known(json!("L4")), known(json!("L5"))];
    assert_eq!(guided(&corpus, &["L4", "L5", "L4"], &both), at(&[]));
    // A calls edge without a location covers its pair.
    for line in [json!("absent"), json!(""), Value::Null] {
        assert_eq!(
            guided(&corpus, &["L4", "L5"], &[known(line.clone())]),
            at(&[]),
            "{line}"
        );
    }
    assert_eq!(
        guided(&corpus, &["L4", "L5"], &[known(json!("L4"))]),
        at(&["L5"])
    );
    let contains =
        json!({"source": "pkg_t_test_leaf", "target": "pkg_api_leaf", "relation": "contains"});
    assert_eq!(
        guided(&corpus, &["L4", "L5"], &[contains]),
        at(&["L4", "L5"])
    );
}

const SUBMODULES: [(&str, &str); 6] = [
    ("pkg/__init__.py", ""),
    ("pkg/mod.py", "def fn():\n    return 1\n"),
    ("pkg/sib.py", "def go():\n    return 2\n"),
    (
        "pkg/caller.py",
        "from . import sib\ndef rel():\n    return sib.go()\n",
    ),
    (
        "main.py",
        "from pkg import mod\ndef run():\n    return mod.fn()\ndef aliased_check():\n    return missing_mod.fn()\n",
    ),
    (
        "alias_user.py",
        "from pkg import mod as m\ndef run_alias():\n    return m.fn()\n",
    ),
];

#[test]
fn from_import_submodule_resolves_imports_and_calls() {
    let result = run(&SUBMODULES);
    assert!(calls(&result, "run()", "fn()"));
    assert!(calls(&result, "run_alias()", "fn()"));
    assert!(calls(&result, "rel()", "go()"));
    assert!(!calls(&result, "aliased_check()", "fn()"));
}

#[test]
fn from_import_submodule_matches_a_full_build_after_edits() {
    let main = format!("{}# edited\n", SUBMODULES[4].1);
    let caller = format!("{}# edited\n", SUBMODULES[3].1);
    let (_, edges) = matches_full_build(
        &SUBMODULES,
        &[
            &[("main.py", Some(&main)), ("pkg/caller.py", Some(&caller))],
            &[("pkg/mod.py", None)],
            &[("pkg/mod.py", Some(SUBMODULES[1].1))],
        ],
    );
    assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 3);
}

const CONFIG: &str = "def get(key):\n    return key\n";

/// Whether `caller` has a call to `config.py`'s `get`, in each file of the
/// extraction of `import config` plus `body`.
fn config_callers(body: &str) -> Vec<String> {
    let app = format!("import config\n\n{body}");
    let result = run(&[("app.py", &app), ("config.py", CONFIG)]);
    id_pairs(&result, "calls")
        .into_iter()
        .filter(|(_, t)| t == "config_get")
        .map(|(s, _)| s)
        .collect()
}

#[test]
fn rebound_receiver_does_not_resolve_into_the_module() {
    for body in [
        "def load(config: dict):\n    return config.get('x')\n",
        "def load(config):\n    return config.get('x')\n",
        "def load(**config):\n    return config.get('x')\n",
        "def load():\n    config = {}\n    return config.get('x')\n",
        "def load(items):\n    for config in items:\n        return config.get('x')\n",
        "def load(settings):\n    def inner():\n        return config.get('x')\n    config = settings\n    return inner\n",
        "def load(config):\n    class Record:\n        value = config.get('x')\n    return Record\n",
        "def load(config):\n    class Record:\n        def render(self):\n            return config.get('x')\n    return Record\n",
        "def load():\n    return lambda config: config.get('x')\n",
    ] {
        // The twin renames only the binding, so the same callers reach the
        // module when nothing shadows it.
        let twin = body
            .replace("config", "other")
            .replace("other.get", "config.get");
        let callers = config_callers(&twin);
        assert!(!callers.is_empty(), "{body}");
        let found = config_callers(body);
        assert!(
            !found.iter().any(|c| callers.contains(c)),
            "{body}: {found:?}"
        );
    }
}

#[test]
fn comprehension_targets_bind_in_their_own_scope() {
    for body in [
        "def load(items):\n    names = [config for config in items]\n    return config.get('x')\n",
        "def load(items):\n    any(config for config in items)\n    return config.get('x')\n",
        "def load(items):\n    keys = {config: 1 for config in items}\n    return config.get('x')\n",
        // The first iterable is read in the enclosing scope.
        "def load():\n    return [config for config in config.get('x')]\n",
        "def load():\n    return {config for config in config.get('x')}\n",
        "def load():\n    return {config: 1 for config in config.get('x')}\n",
        "def load():\n    return (config for config in config.get('x'))\n",
        // So is a lambda's default.
        "def load():\n    return lambda config=config.get('x'): config\n",
        "def load(other):\n    return config.get('x')\n",
    ] {
        assert!(
            config_callers(body).contains(&"app_load".to_string()),
            "{body}"
        );
    }
    let real = "\n\ndef real():\n    return config.get('x')\n";
    for body in [
        "def load(items):\n    return [config.get('x') for config in items]\n",
        "def load(items):\n    return [row for config in items for row in config.get('x')]\n",
    ] {
        let found = config_callers(&format!("{body}{real}"));
        assert!(found.contains(&"app_real".to_string()), "{body}");
        assert!(!found.contains(&"app_load".to_string()), "{body}");
    }
}

#[test]
fn nested_function_global_receiver_uses_the_module_binding() {
    let found = config_callers(
        "def load(config):\n    def inner():\n        global config\n        return config.get('x')\n    return inner\n",
    );
    assert!(!found.is_empty());
}

#[test]
fn parameter_named_like_an_imported_class() {
    let result = run(&[
        (
            "app.py",
            "from models import User\n\n\ndef shadowed(User):\n    return User.save()\n\n\ndef real():\n    return User.save()\n",
        ),
        (
            "models.py",
            "class User:\n    def save(self):\n        pass\n",
        ),
    ]);
    assert!(!calls(&result, "shadowed()", ".save()"));
    assert!(calls(&result, "real()", ".save()"));
}

#[test]
fn a_shadowed_receiver_stays_unbound_after_an_edit() {
    let app = "import config\n\n\ndef load(config):\n    return config.get('x')\n\n\ndef real():\n    return config.get('x')\n";
    let edited = format!("{app}# edited\n");
    let (_, edges) = matches_full_build(
        &[("app.py", app), ("config.py", CONFIG)],
        &[&[("app.py", Some(&edited))]],
    );
    let calls: Vec<_> = edges.iter().filter(|e| e.2 == "calls").collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "app_real");
}
