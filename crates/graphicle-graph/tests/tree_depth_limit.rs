//! The parse-tree depth limit: a file whose syntax tree nests deeper than
//! `MAX_TREE_DEPTH` is skipped, reported as a failed source with upstream's
//! `recursion_limit_exceeded` error, instead of walked by the recursive
//! extractors. Graphicle's own hardening (upstream skips such a file when
//! Python's recursion limit is exceeded). Each language family gets a
//! generated file of nested brackets just past the limit; the same run
//! still extracts an ordinary file next to it.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::base::{
    MAX_TREE_DEPTH, TOO_DEEP_ERROR, TooDeepScope, note_too_deep, parse_or_decline,
    parse_within_depth, tree_depth,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "support/deep_nesting.rs"]
mod deep;
use deep::{COMPOUND, FAMILIES, depth_of, nested, steps_within};

/// An ordinary file per family, to show the run goes on.
fn ordinary(name: &str) -> (&'static str, &'static str) {
    match Path::new(name).extension().and_then(|e| e.to_str()) {
        Some("py") => ("ok.py", "def fine():\n    return 1\n"),
        Some("sh") => ("ok.sh", "fine() {\n  echo 1\n}\n"),
        Some("go") => ("ok.go", "package deep\n\nfunc Fine() int { return 1 }\n"),
        _ => ("ok.js", "function fine() { return 1; }\n"),
    }
}

fn run(root: &Path, paths: &[PathBuf]) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

#[test]
fn files_nested_past_the_limit_are_skipped_in_every_family() {
    for spec in FAMILIES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let deep = root.join(spec.0);
        std::fs::write(&deep, nested(spec, MAX_TREE_DEPTH + 50)).unwrap();
        let (ok_name, ok_text) = ordinary(spec.0);
        let ok = root.join(ok_name);
        std::fs::write(&ok, ok_text).unwrap();
        let out = run(&root, &[deep.clone(), ok.clone()]);
        let deep_text = deep.to_string_lossy().into_owned();
        let failed = strings(&out["failed_sources"]);
        assert!(failed.contains(&deep_text), "{}: {failed:?}", spec.0);
        let content = strings(&out["content_failed_sources"]);
        assert!(content.contains(&deep_text), "{}: {content:?}", spec.0);
        assert!(
            !failed.contains(&ok.to_string_lossy().into_owned()),
            "{}: {failed:?}",
            spec.0
        );
        let sources: Vec<String> = out["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["source_file"].as_str())
            .map(str::to_string)
            .collect();
        assert!(
            sources.iter().all(|s| !s.ends_with(spec.0)),
            "{}: nodes from the skipped file",
            spec.0
        );
        assert!(
            sources.iter().any(|s| s.ends_with(ok_name)),
            "{}: the ordinary file was not extracted",
            spec.0
        );
    }
}

#[test]
fn a_skipped_file_records_the_recursion_limit_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let deep = root.join("deep.py");
    std::fs::write(&deep, nested(&FAMILIES[0], MAX_TREE_DEPTH + 10)).unwrap();
    let result = graphicle::extract::extract_file(&deep, Some(&root));
    assert_eq!(result["error"], TOO_DEEP_ERROR, "{result}");
    assert_eq!(result["content_failure"], true, "{result}");
    assert_eq!(result["nodes"], serde_json::json!([]));
}

#[test]
fn tree_depth_counts_levels_without_recursion() {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .unwrap();
    let shallow = parser.parse("x = 1\n", None).unwrap();
    let base = tree_depth(&shallow, usize::MAX);
    assert!(base >= 3, "{base}");
    // Each pair of brackets adds a level.
    let deeper = parser.parse(nested(&FAMILIES[0], 10), None).unwrap();
    assert!(tree_depth(&deeper, usize::MAX) >= base + 10);
    // The count stops just past `stop`.
    let deep = parser.parse(nested(&FAMILIES[0], 50_000), None).unwrap();
    assert_eq!(tree_depth(&deep, 100), 101);
    assert!(tree_depth(&deep, usize::MAX) > 50_000);
}

/// Every family's file just under the limit (ten levels below it), and
/// the compound files likewise, beside one ordinary file per extension.
fn just_under_the_limit(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut deep = vec![];
    for spec in FAMILIES {
        let path = root.join(spec.0);
        std::fs::write(&path, nested(spec, MAX_TREE_DEPTH - 10)).unwrap();
        deep.push(path);
    }
    for spec in COMPOUND {
        let steps = steps_within(spec, MAX_TREE_DEPTH - 10);
        assert!(
            depth_of(spec, steps) > MAX_TREE_DEPTH - 40,
            "{}: {steps} steps",
            spec.0
        );
        let path = root.join(spec.0);
        std::fs::write(&path, nested(spec, steps)).unwrap();
        deep.push(path);
    }
    let mut ordinary_files = vec![];
    for k in 0..10 {
        let path = root.join(format!("ok_{k}.py"));
        std::fs::write(&path, format!("def fine_{k}():\n    return {k}\n")).unwrap();
        ordinary_files.push(path);
    }
    (deep, ordinary_files)
}

/// No deep file failed, and every compound file (each declares a symbol)
/// has a node.
fn all_extracted(out: &Value, deep: &[PathBuf], path_name: &str) {
    let failed = strings(&out["failed_sources"]);
    for path in deep {
        let text = path.to_string_lossy().into_owned();
        assert!(!failed.contains(&text), "{path_name}: {text} failed");
    }
    let sources: Vec<String> = out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["source_file"].as_str())
        .map(str::to_string)
        .collect();
    for spec in COMPOUND {
        assert!(
            sources.iter().any(|s| s.ends_with(spec.0)),
            "{path_name}: no node from {}",
            spec.0
        );
    }
}

fn extract_on(root: &Path, paths: &[PathBuf], parallel: bool) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("graphicle-out")),
            use_cache: false,
            parallel,
            max_workers: Some(4),
            ..Default::default()
        },
    )
    .unwrap()
}

/// A file just under the limit extracts without exhausting the stack on
/// every path that extracts, in this debug build too (whose frames are
/// larger than a release build's): sequentially and on the workers of a
/// parallel run, called from a thread with Rust's default 2 MiB stack (a
/// library caller's), and on a live-watch thread
/// (`graphicle::par::spawn_parse_thread`). The program's own command
/// thread is covered by cli/tests/deep_nesting.rs.
#[test]
fn files_just_under_the_limit_extract_on_every_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (deep, ordinary_files) = just_under_the_limit(&root);
    let all: Vec<PathBuf> = deep.iter().chain(&ordinary_files).cloned().collect();
    assert!(all.len() >= 20, "a parallel run needs 20 files");
    for (path_name, parallel) in [("sequential", false), ("parallel", true)] {
        let (r, p) = (root.clone(), all.clone());
        let out = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || extract_on(&r, &p, parallel))
            .unwrap()
            .join()
            .unwrap();
        all_extracted(&out, &deep, path_name);
    }
    let (r, p) = (root.clone(), all.clone());
    let out =
        graphicle::par::spawn_parse_thread("live-watch-test", move || extract_on(&r, &p, false))
            .unwrap()
            .join()
            .unwrap();
    all_extracted(&out, &deep, "live watch");
}

/// Compound nesting past the limit is skipped like nested brackets.
#[test]
fn compound_nesting_past_the_limit_is_skipped() {
    for spec in COMPOUND {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(spec.0);
        let steps = steps_within(spec, MAX_TREE_DEPTH + 50);
        assert!(depth_of(spec, steps) > MAX_TREE_DEPTH, "{}", spec.0);
        std::fs::write(&path, nested(spec, steps)).unwrap();
        let out = run(&root, std::slice::from_ref(&path));
        let failed = strings(&out["failed_sources"]);
        assert!(
            failed.contains(&path.to_string_lossy().into_owned()),
            "{}: {failed:?}",
            spec.0
        );
    }
}

fn python_parser() -> tree_sitter::Parser {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .unwrap();
    parser
}

#[test]
fn only_the_extracted_files_refusals_skip_it() {
    let file = Path::new("/project/a.py");
    // Refusals of other files, however many, are not kept, and do not hide
    // the file's own refusal.
    let scope = TooDeepScope::begin(file);
    for i in 0..40 {
        note_too_deep(
            Some(PathBuf::from(format!("/project/other{i}.py")).as_path()),
            600,
        );
    }
    assert_eq!(scope.take(), None);
    let scope = TooDeepScope::begin(file);
    for i in 0..40 {
        note_too_deep(
            Some(PathBuf::from(format!("/project/other{i}.py")).as_path()),
            600,
        );
    }
    note_too_deep(Some(file), 700);
    assert_eq!(scope.take(), Some(700));
    let scope = TooDeepScope::begin(file);
    for i in 0..40 {
        note_too_deep(
            Some(PathBuf::from(format!("/project/other{i}.py")).as_path()),
            600,
        );
    }
    note_too_deep(None, 650);
    assert_eq!(scope.take(), Some(650));
}

#[test]
fn a_refusal_outside_an_extraction_is_not_carried_into_the_next() {
    note_too_deep(None, 600);
    note_too_deep(Some(Path::new("/project/a.py")), 600);
    let scope = TooDeepScope::begin(Path::new("/project/a.py"));
    assert_eq!(scope.take(), None);
}

#[test]
fn a_nested_extraction_keeps_the_outer_files_refusals() {
    let outer = TooDeepScope::begin(Path::new("/project/outer.py"));
    note_too_deep(None, 600);
    let inner = TooDeepScope::begin(Path::new("/project/inner.py"));
    assert_eq!(inner.take(), None);
    assert_eq!(outer.take(), Some(600));
    // Dropped without `take`, a scope restores the outer state too.
    let outer = TooDeepScope::begin(Path::new("/project/outer.py"));
    {
        let _inner = TooDeepScope::begin(Path::new("/project/inner.py"));
        note_too_deep(None, 900);
    }
    assert_eq!(outer.take(), None);
}

#[test]
fn a_declined_speculative_parse_does_not_skip_the_file() {
    let deep = nested(&FAMILIES[0], MAX_TREE_DEPTH + 10);
    let mut parser = python_parser();
    let scope = TooDeepScope::begin(Path::new("/project/a.py"));
    assert!(parse_or_decline(&mut parser, &deep).is_none());
    assert!(parse_or_decline(&mut parser, "x = 1\n").is_some());
    assert_eq!(scope.take(), None);
    let scope = TooDeepScope::begin(Path::new("/project/a.py"));
    assert!(parse_within_depth(&mut parser, &deep).is_none());
    assert!(scope.take().is_some_and(|d| d > MAX_TREE_DEPTH));
}

/// A Pascal unit past the limit is skipped, called directly too: the regex
/// fallback (for a unit the grammar cannot parse) does not stand in for it.
#[test]
fn a_pascal_unit_past_the_limit_is_skipped_not_regex_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("Deep.pas");
    let n = MAX_TREE_DEPTH + 50;
    std::fs::write(
        &path,
        format!(
            "program Deep;\nvar x: Integer;\nprocedure Fine;\nbegin\nend;\nbegin\n  x := {}1{};\nend.\n",
            "(".repeat(n),
            ")".repeat(n)
        ),
    )
    .unwrap();
    let direct = graphicle::extractors::pascal::extract(&path).unwrap();
    assert_eq!(direct["error"], TOO_DEEP_ERROR, "{direct}");
    assert_eq!(direct["nodes"], serde_json::json!([]), "{direct}");
    let result = graphicle::extract::extract_file(&path, Some(&root));
    assert_eq!(result["error"], TOO_DEEP_ERROR, "{result}");
    assert_eq!(result["nodes"], serde_json::json!([]));
}

/// The precise Python pass leaves out a file the main pass skipped for its
/// depth: no edge comes from or leads into it.
#[test]
fn the_precise_pass_leaves_out_a_file_skipped_for_its_depth() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let deep = root.join("deep.py");
    std::fs::write(
        &deep,
        format!(
            "def f():\n    pass\n\n\ndef g():\n    f()\n\n\nx = {}\n",
            nested(&("", "", "(", "1", ")", ""), MAX_TREE_DEPTH + 50)
        ),
    )
    .unwrap();
    let ok = root.join("ok.py");
    std::fs::write(
        &ok,
        "import deep\nfrom deep import f\n\n\ndef h():\n    deep.f()\n    f()\n",
    )
    .unwrap();
    let out = extract(
        &[deep.clone(), ok],
        &ExtractOptions {
            root: Some(root),
            parallel: false,
            use_cache: false,
            precise: true,
            ..Default::default()
        },
    )
    .unwrap();
    let deep_text = deep.to_string_lossy().into_owned();
    assert!(
        strings(&out["failed_sources"]).contains(&deep_text),
        "{}",
        out["failed_sources"]
    );
    let ids: std::collections::HashSet<&str> = out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    for e in out["edges"].as_array().unwrap() {
        // The precise pass's edges (`points_to`, `super_call`).
        if e["relation"] != "calls"
            || !matches!(e["resolution"].as_str(), Some("points_to" | "super_call"))
        {
            continue;
        }
        let sf = e["source_file"].as_str().unwrap_or("");
        assert!(!sf.ends_with("deep.py"), "edge from the skipped file: {e}");
        for end in ["source", "target"] {
            let id = e[end].as_str().unwrap_or("");
            assert!(ids.contains(id), "edge {end} {id} is no node: {e}");
        }
    }
}

/// A YAML stream of `n` nested block sequences, a project file and a Maven
/// POM of `n` nested elements.
fn yaml_and_xml(n: usize) -> [(&'static str, String); 3] {
    let elements = format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
    [
        ("deep.yaml", format!("{}x\n", "- ".repeat(n))),
        ("Deep.csproj", format!("<Project>{elements}</Project>\n")),
        (
            "pom.xml",
            format!("<project><artifactId>deep</artifactId>{elements}</project>\n"),
        ),
    ]
}

/// The YAML reader and the XML readers keep the limit: a file nested past
/// it is skipped with the same error, called from any thread, and one
/// nested 100,000 deep is refused before the parser (which recurses per
/// level) reads it.
#[test]
fn yaml_and_xml_nested_past_the_limit_are_skipped() {
    let cases = [MAX_TREE_DEPTH + 50, 100_000]
        .into_iter()
        .flat_map(yaml_and_xml);
    for (name, text) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let result = graphicle::extract::extract_file(&path, Some(&root));
        assert_eq!(result["error"], TOO_DEEP_ERROR, "{name}: {result}");
        assert_eq!(result["content_failure"], true, "{name}: {result}");
        assert_eq!(result["nodes"], serde_json::json!([]), "{name}");
    }
}

/// Just under the limit they are read without exhausting a parse thread's
/// stack: the project file and the POM extract; the YAML stream is refused
/// as before by the loader's own nesting check (128 levels), not skipped.
#[test]
fn yaml_and_xml_just_under_the_limit_are_read() {
    for (name, text) in yaml_and_xml(MAX_TREE_DEPTH - 10) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let (p, r) = (path.clone(), root.clone());
        let result = graphicle::par::spawn_parse_thread("reader-test", move || {
            graphicle::extract::extract_file(&p, Some(&r))
        })
        .unwrap()
        .join()
        .unwrap();
        assert_ne!(result["error"], TOO_DEEP_ERROR, "{name}: {result}");
        if name == "deep.yaml" {
            assert_eq!(
                result["error"], "Recursive or excessively nested YAML",
                "{result}"
            );
        } else {
            assert!(result["error"].is_null(), "{name}: {result}");
            assert!(
                !result["nodes"].as_array().unwrap().is_empty(),
                "{name}: {result}"
            );
        }
    }
}

/// Front matter nested past the limit is not loaded; the Markdown file is
/// still extracted (front matter keeps its flat fallback).
#[test]
fn deep_front_matter_does_not_skip_its_markdown_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("notes.md");
    std::fs::write(
        &path,
        format!(
            "---\ntitle: Notes\ntags: {}x\n---\n\n# Heading\n\nText.\n",
            "- ".repeat(MAX_TREE_DEPTH + 50)
        ),
    )
    .unwrap();
    let result = graphicle::extract::extract_file(&path, Some(&root));
    assert!(result["error"].is_null(), "{result}");
    assert!(
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"].as_str().is_some_and(|l| l.contains("Heading"))),
        "{result}"
    );
}

/// The precise JavaScript pass (oxc, `--precise`) reads files just under the
/// limit on its parse-stack workers, and leaves out a file past it, which
/// the main pass skipped.
#[cfg(feature = "precise-js")]
#[test]
fn the_precise_javascript_pass_keeps_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for spec in FAMILIES
        .iter()
        .filter(|s| s.0.ends_with(".js") || s.0.ends_with(".ts"))
    {
        let path = root.join(spec.0);
        std::fs::write(&path, nested(spec, MAX_TREE_DEPTH - 10)).unwrap();
        paths.push(path);
    }
    for spec in COMPOUND.iter().filter(|s| s.0.ends_with(".js")) {
        let path = root.join(spec.0);
        let steps = steps_within(spec, MAX_TREE_DEPTH - 10);
        std::fs::write(&path, nested(spec, steps)).unwrap();
        paths.push(path);
    }
    let past = root.join("past.js");
    std::fs::write(&past, nested(&FAMILIES[1], MAX_TREE_DEPTH + 50)).unwrap();
    let ok = root.join("ok.js");
    std::fs::write(
        &ok,
        "function fine() { return 1; }\nfunction main() { return fine(); }\n",
    )
    .unwrap();
    paths.push(past.clone());
    paths.push(ok);
    let (r, p) = (root.clone(), paths.clone());
    let out = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            extract(
                &p,
                &ExtractOptions {
                    root: Some(r),
                    use_cache: false,
                    parallel: false,
                    precise: true,
                    ..Default::default()
                },
            )
            .unwrap()
        })
        .unwrap()
        .join()
        .unwrap();
    let failed = strings(&out["failed_sources"]);
    assert_eq!(
        failed,
        vec![past.to_string_lossy().into_owned()],
        "{failed:?}"
    );
}
