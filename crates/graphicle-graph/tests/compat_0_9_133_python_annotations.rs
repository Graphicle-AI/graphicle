// Adapted from Graphify 0.9.133 (70897f52, #6176), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_external_import_calls.py
//! Python annotations name the type their file imports: a type of an
//! external module never becomes a reference to a project class of that
//! name.
mod compat133;
use compat133::*;
use std::collections::BTreeSet;

/// `(source, context, target file name)` of every reference, extracted
/// twice: once cold, once from the AST cache.
fn references(files: &[(&str, &str)]) -> BTreeSet<(String, String, String)> {
    let corpus = Corpus::new();
    let paths = write_all(&corpus, files);
    let read = || {
        let result = corpus.extract(&paths);
        edges(&result)
            .iter()
            .filter(|e| e["relation"] == "references")
            .map(|e| {
                (
                    e["source"].as_str().unwrap().to_string(),
                    e["context"].as_str().unwrap_or("").to_string(),
                    source_of(&result, e["target"].as_str().unwrap()),
                )
            })
            .collect::<BTreeSet<_>>()
    };
    let cold = read();
    assert_eq!(read(), cold, "a warm cache changed the references");
    cold
}

fn reference_targets(files: &[(&str, &str)]) -> Vec<String> {
    let result = run(files);
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

fn refs(expected: &[(&str, &str, &str)]) -> BTreeSet<(String, String, String)> {
    expected
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

#[test]
fn annotation_respects_the_import() {
    for (declaration, target) in [
        ("from fastapi import Request", ""),
        ("from fastapi import Incoming as Request", ""),
        ("from models import Request", "models.py"),
        ("", "models.py"),
    ] {
        let app = format!("{declaration}\ndef handler(req: Request) -> list[Request]: pass\n");
        assert_eq!(
            references(&[
                ("app.py", &app),
                ("models.py", "class Request: pass\n"),
                (
                    "local.py",
                    "from models import Request\ndef make() -> Request: pass\n"
                ),
            ]),
            refs(&[
                ("app_handler", "parameter_type", target),
                ("app_handler", "generic_arg", target),
                ("local_make", "return_type", "models.py"),
            ]),
            "{declaration}"
        );
    }
}

#[test]
fn annotation_finds_a_package_under_another_source_root() {
    assert_eq!(
        references(&[
            (
                "app.py",
                "from pkg import Request\ndef handle(req: Request): pass\n"
            ),
            ("lib/pkg/__init__.py", "class Request: pass\n"),
        ]),
        refs(&[("app_handle", "parameter_type", "lib/pkg/__init__.py")])
    );
}

#[test]
fn annotation_respects_a_local_class_after_the_import() {
    let (definition, handler) = ("class Request: pass\n", "def handle(req: Request): pass\n");
    for body in [
        format!("{handler}{definition}"),
        format!("{definition}{handler}"),
    ] {
        let app =
            format!("from __future__ import annotations\nfrom fastapi import Request\n{body}");
        assert_eq!(
            reference_targets(&[("app.py", &app)]),
            ["app_request"],
            "{body}"
        );
    }
}

#[test]
fn deferred_annotation_follows_a_module_rebinding() {
    for (binding, target) in [
        ("def Config(): pass", "app_config"),
        ("if True:\n    class Config: pass", "app_config"),
        ("import models\nConfig = models.Config", "models_config"),
        ("from models import Local\nConfig = Local", "models_local"),
    ] {
        let app = format!(
            "from __future__ import annotations\nfrom ext import Config\ndef handle(c: Config): pass\n{binding}\n"
        );
        let mut files = vec![("app.py", app.as_str())];
        if binding.contains("models") {
            files.push(("models.py", "class Config: pass\nclass Local: pass\n"));
        }
        assert_eq!(reference_targets(&files), [target], "{binding}");
    }
}

#[test]
fn namespace_submodule_annotation_reaches_the_submodule() {
    assert_eq!(
        reference_targets(&[
            (
                "app.py",
                "from nspkg import models as m, missing\ndef f(x: m.Response): pass\n"
            ),
            ("nspkg/models.py", "class Response: pass\n"),
        ]),
        ["nspkg_models_response"]
    );
}

#[test]
fn qualified_annotations_keep_distinct_modules() {
    for (declaration, name) in [
        ("import requests", "requests"),
        ("import requests as r", "r"),
        ("from ext import api as r", "r"),
    ] {
        let app = format!(
            "{declaration}\nimport models as local\ndef handle(x: {name}.Response, y: local.Response) -> list[{name}.Response]: pass\n"
        );
        assert_eq!(
            references(&[("app.py", &app), ("models.py", "class Response: pass\n")]),
            refs(&[
                ("app_handle", "generic_arg", ""),
                ("app_handle", "parameter_type", ""),
                ("app_handle", "parameter_type", "models.py"),
            ]),
            "{declaration}"
        );
    }
}

#[test]
fn class_supersedes_an_earlier_annotation_alias() {
    assert_eq!(
        reference_targets(&[
            (
                "app.py",
                "from ext import Config\nfrom models import Local\nConfig = Local\nclass Config: pass\ndef handle(c: Config): pass\n"
            ),
            ("models.py", "class Local: pass\n"),
        ]),
        ["app_config"]
    );
}

#[test]
fn annotations_match_a_full_build_after_an_edit() {
    let app = "import models as local\nfrom fastapi import Request\nfrom models import Response\ndef handle(x: local.Response, y: Request) -> Response: pass\n";
    let edited = format!("{app}# edited\n");
    let models = "class Request: pass\nclass Response: pass\n";
    let (_, edges) = matches_full_build(
        &[("app.py", app), ("models.py", models)],
        &[
            &[("app.py", Some(&edited))],
            &[("models.py", None)],
            &[("models.py", Some(models))],
        ],
    );
    assert!(
        edges.contains(&edge(
            "app_handle",
            "models_response",
            "references",
            "EXTRACTED"
        )),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.1 == "models_request" && e.2 == "references"),
        "{edges:?}"
    );
}
