// Adapted from Graphify 0.9.128, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_markdown_code_spans.py
//! Markdown citations ported from Graphify 0.9.105 (#4804, #4806): a bare,
//! prose-like free function name needs its defining file, or a symbol from
//! it, cited in the same section chain; source-file spans and links are file
//! citations, a link to a scanned file is a page -> file reference, and a
//! reference-style link counts where it is used, not where it is defined.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::markdown::{code_span_mention, extract_markdown};
use graphicle::markdown_resolution::{match_cited_file_any_form, resolve_markdown_mentions};
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        graphicle::rcfile::set_language_overrides(None);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, text).unwrap();
        path
    }
    fn extract(&self, files: &[(&str, &str)]) -> Value {
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(rel, text)| self.write(rel, text))
            .collect();
        extract(
            &paths,
            &ExtractOptions {
                root: Some(self.root.clone()),
                cache_root: Some(self.root.join("graphify-out")),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap()
    }
}

fn extract_files(files: &[(&str, &str)]) -> Value {
    Fixture::new().extract(files)
}

/// `_node`: the id of the node labelled `label` whose source holds `source`.
fn node(r: &Value, label: &str, source: &str) -> String {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["source_file"].as_str().unwrap_or("").contains(source))
        .unwrap_or_else(|| panic!("no node {label} in {source}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// `_references`: the `references` edges by (source, target).
fn references(r: &Value) -> BTreeMap<(String, String), Value> {
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                (
                    e["source"].as_str().unwrap().to_owned(),
                    e["target"].as_str().unwrap().to_owned(),
                ),
                e.clone(),
            )
        })
        .collect()
}

fn cited_by(r: &Value, source: &str) -> BTreeSet<String> {
    references(r)
        .into_keys()
        .filter(|(s, _)| s == source)
        .map(|(_, t)| t)
        .collect()
}

fn has(r: &Value, source: &str, target: &str) -> bool {
    references(r).contains_key(&(source.to_owned(), target.to_owned()))
}

const CHARTS_TWO: &str =
    "export function palette() { return 'dark'; }\nexport function token(name) { return name; }\n";
const CHARTS_TOKEN: &str = "export function token(name) { return name; }\n";
const DEPLOY_PY: &str = "class Deployer:\n    pass\n\ndef deploy():\n    pass\n";

#[test]
fn source_file_spans_classify_as_file_citations() {
    // test_code_span_mentions_are_classified (#4804).
    let file = |path: &str| Some((Some(path.to_owned()), vec![]));
    assert_eq!(code_span_mention("setup.py"), file("setup.py"));
    assert_eq!(code_span_mention("src/widget.py"), file("src/widget.py"));
    assert_eq!(code_span_mention("README.md"), None);
    assert_eq!(code_span_mention("docs/notes.mdx"), None);
    for span in ["git revert", "x = 1", "a-b", "--flag", ""] {
        assert_eq!(code_span_mention(span), None, "{span}");
    }
}

#[test]
fn bare_lowercase_word_does_not_link_to_an_unrelated_function() {
    let r = extract_files(&[
        (
            "web/charts.js",
            "export function token(name) {\n  return name;\n}\n",
        ),
        (
            "docs/feed.md",
            "# Quote feed\n\nThe client sends the API key as the `token` query parameter.\n",
        ),
    ]);
    assert!(cited_by(&r, &node(&r, "Quote feed", "")).is_empty());
}

#[test]
fn bare_function_survives_when_the_document_cites_another_symbol_from_its_file() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TWO),
        (
            "docs/feed.md",
            "# Quote feed\n\nWalks through charts, mentions `palette()` and then `token`.\n",
        ),
    ]);
    let feed = node(&r, "Quote feed", "");
    assert!(has(&r, &feed, &node(&r, "token()", "charts.js")));
    assert!(has(&r, &feed, &node(&r, "palette()", "charts.js")));
}

#[test]
fn bare_function_with_parentheses_still_resolves() {
    let r = extract_files(&[
        ("deploy.py", "def deploy():\n    pass\n"),
        ("notes.md", "# Notes\n\nRun `deploy()` after the tests.\n"),
    ]);
    assert!(has(
        &r,
        &node(&r, "Notes", ""),
        &node(&r, "deploy()", "deploy.py")
    ));
}

#[test]
fn bare_function_survives_when_a_class_in_its_file_is_cited() {
    let r = extract_files(&[
        ("deploy.py", DEPLOY_PY),
        ("notes.md", "# Notes\n\nUse `Deployer` then run `deploy`.\n"),
    ]);
    assert!(has(
        &r,
        &node(&r, "Notes", ""),
        &node(&r, "deploy()", "deploy.py")
    ));
}

#[test]
fn function_evidence_cited_in_another_document_does_not_count() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TWO),
        ("a.md", "# A\n\nUses `palette()`.\n"),
        ("b.md", "# B\n\nSends `token`.\n"),
    ]);
    assert!(cited_by(&r, &node(&r, "B", "")).is_empty());
}

#[test]
fn bare_function_survives_when_file_is_cited() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/span.md",
            "# Span\n\n- `web/charts.js` uses `token` to read styles.\n",
        ),
        (
            "docs/link.md",
            "# Link\n\nSee [charts](../web/charts.js). Uses `token`.\n",
        ),
    ]);
    let token = node(&r, "token()", "charts.js");
    assert!(has(&r, &node(&r, "Span", ""), &token));
    assert!(has(&r, &node(&r, "Link", ""), &token));
}

#[test]
fn two_bare_functions_from_one_file_with_no_other_citation_yield_no_edge() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TWO),
        ("notes.md", "# Notes\n\nCalls `palette` then `token`.\n"),
    ]);
    assert!(cited_by(&r, &node(&r, "Notes", "")).is_empty());
}

#[test]
fn bare_function_resolves_when_class_is_cited_after_it_in_document() {
    let r = extract_files(&[
        ("deploy.py", DEPLOY_PY),
        (
            "notes.md",
            "# Notes\n\nRun `deploy` first. Then use `Deployer`.\n",
        ),
    ]);
    let notes = node(&r, "Notes", "");
    assert!(has(&r, &notes, &node(&r, "deploy()", "deploy.py")));
    assert!(has(&r, &notes, &node(&r, "Deployer", "deploy.py")));
}

#[test]
fn bare_function_survives_with_path_qualified_evidence() {
    let r = extract_files(&[
        ("deploy.py", DEPLOY_PY),
        (
            "notes.md",
            "# Notes\n\nSee `deploy.py::Deployer`. Then run `deploy`.\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Notes", ""),
        &node(&r, "deploy()", "deploy.py")
    ));
}

#[test]
fn target_with_no_source_file_is_safely_skipped() {
    let per_file = vec![json!({"raw_calls": [
        {"caller_nid": "doc_notes", "callee": "sourceless", "language": "markdown",
         "context": "sourceless", "source_file": "notes.md", "source_location": "L1"},
    ]})];
    let nodes = vec![
        json!({"id": "doc_notes", "label": "Notes", "file_type": "document", "source_file": "notes.md"}),
        json!({"id": "code_sourceless", "label": "sourceless()", "file_type": "code",
               "_callable": true, "source_file": ""}),
    ];
    let mut edges: Vec<Value> = vec![];
    resolve_markdown_mentions(&per_file, &nodes, &mut edges);
    assert!(!edges.iter().any(|e| e["relation"] == "references"));
}

#[test]
fn nested_class_resolves_standalone() {
    let r = extract_files(&[
        ("tree.py", "class Outer:\n    class Inner:\n        pass\n"),
        ("notes.md", "# Notes\n\nUse `Inner`.\n"),
    ]);
    assert!(has(
        &r,
        &node(&r, "Notes", ""),
        &node(&r, "Inner", "tree.py")
    ));
}

#[test]
fn snake_case_or_camel_case_function_resolves_without_file_citation() {
    let r = extract_files(&[
        (
            "build.py",
            "def deduplicate_by_label():\n    pass\n\ndef buildFromJson():\n    pass\n",
        ),
        (
            "notes.md",
            "# Notes\n\nCalls `deduplicate_by_label` and `buildFromJson`.\n",
        ),
    ]);
    let notes = node(&r, "Notes", "");
    assert!(has(
        &r,
        &notes,
        &node(&r, "deduplicate_by_label()", "build.py")
    ));
    assert!(has(&r, &notes, &node(&r, "buildFromJson()", "build.py")));
}

#[test]
fn parenthesized_citation_under_h1_licenses_a_bare_mention_under_h2() {
    let r = extract_files(&[
        (
            "web/charts.js",
            "export function palette() { return 'dark'; }\n",
        ),
        (
            "docs/guide.md",
            "# Overview\n\nCall `palette()` to configure theme.\n\n## Details\n\nReads `palette` for current colors.\n",
        ),
    ]);
    let palette = node(&r, "palette()", "charts.js");
    assert!(has(&r, &node(&r, "Overview", ""), &palette));
    assert!(has(&r, &node(&r, "Details", ""), &palette));
}

#[test]
fn link_to_scanned_source_file_is_a_reference_and_licenses_bare_mentions() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/guide.md",
            "# Guide\n\nSee [charts](../web/charts.js). Sends `token`.\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Guide", ""),
        &node(&r, "token()", "charts.js")
    ));
    let key = (node(&r, "guide.md", ""), node(&r, "charts.js", "charts.js"));
    assert_eq!(references(&r)[&key]["confidence"], "EXTRACTED");
}

#[test]
fn extract_markdown_records_a_source_file_link_as_a_citation() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("docs").join("guide.md");
    fs::create_dir_all(doc.parent().unwrap()).unwrap();
    fs::write(
        &doc,
        "# Guide\n\nSee [charts](../web/charts.js) and `token`.\n",
    )
    .unwrap();
    let r = extract_markdown(&doc).unwrap();
    assert!(
        r["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["relation"] == "contains")
    );
    let page = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_kind"] == "page")
        .unwrap()["id"]
        .clone();
    let calls = r["raw_calls"].as_array().unwrap();
    let citations: Vec<&Value> = calls
        .iter()
        .filter(|rc| rc["callee"] == "" && rc.get("path").is_some())
        .collect();
    let pairs: Vec<(Value, Value)> = citations
        .iter()
        .map(|rc| (rc["caller_nid"].clone(), rc["path"].clone()))
        .collect();
    assert_eq!(pairs, vec![(page, json!("../web/charts.js"))]);
    assert!(citations.iter().all(|rc| rc["file_link"] == true));
    let symbols: Vec<&Value> = calls
        .iter()
        .filter(|rc| rc.get("path").is_none())
        .map(|rc| &rc["callee"])
        .collect();
    assert_eq!(symbols, vec![&json!("token")]);
}

#[test]
fn link_to_unscanned_source_file_yields_no_edge_or_phantom() {
    let f = Fixture::new();
    f.write("outside/script.py", "def run():\n    pass\n");
    let r = f.extract(&[(
        "docs/guide.md",
        "# Guide\n\nSee [script](../outside/script.py).\n",
    )]);
    assert!(
        r["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["relation"] == "contains")
    );
}

#[test]
fn wikilink_to_scanned_source_file_yields_only_a_file_edge() {
    let r = extract_files(&[
        ("setup.py", "def setup():\n    pass\n"),
        ("docs/guide.md", "# Guide\n\nSee [[setup.py]].\n"),
    ]);
    let keys: HashSet<(String, String)> = references(&r).into_keys().collect();
    let want = HashSet::from([(node(&r, "guide.md", ""), node(&r, "setup.py", "setup.py"))]);
    assert_eq!(keys, want);
}

#[test]
fn single_word_pascal_case_function_resolves_standalone() {
    let r = extract_files(&[
        ("worker.go", "package worker\n\nfunc Serve() {}\n"),
        ("docs/guide.md", "# Guide\n\n`Serve` starts the server.\n"),
    ]);
    assert!(has(
        &r,
        &node(&r, "Guide", ""),
        &node(&r, "Serve()", "worker.go")
    ));
}

#[test]
fn single_word_lowercase_function_still_needs_evidence() {
    let r = extract_files(&[
        ("worker.go", "package worker\n\nfunc serve() {}\n"),
        ("docs/guide.md", "# Guide\n\n`serve` starts the server.\n"),
    ]);
    assert!(cited_by(&r, &node(&r, "Guide", "")).is_empty());
}

fn graph_references(dir: &Path) -> BTreeSet<(String, String)> {
    let data: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    data["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_owned(),
                e["target"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn file_citation_evidence_survives_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let corpus = dir.path().canonicalize().unwrap();
    fs::create_dir_all(corpus.join("docs")).unwrap();
    fs::create_dir_all(corpus.join("web")).unwrap();
    fs::write(corpus.join("web/charts.js"), CHARTS_TOKEN).unwrap();
    let doc = corpus.join("docs/guide.md");
    fs::write(
        &doc,
        "# Guide\n\nSee [charts](../web/charts.js). Sends `token`.\n",
    )
    .unwrap();
    let options = |changed: Option<Vec<PathBuf>>| RebuildOptions {
        changed_paths: changed,
        acquire_lock: false,
        no_cluster: true,
        ..Default::default()
    };
    assert!(watch::rebuild(&corpus, &options(None)).unwrap().success);
    let expected = graph_references(&corpus);
    // The doc -> file link reference and the licensed mention edge.
    assert_eq!(expected.len(), 2, "{expected:?}");

    let text = fs::read_to_string(&doc).unwrap();
    fs::write(&doc, format!("{text}\nStill `token`.\n")).unwrap();
    assert!(
        watch::rebuild(&corpus, &options(Some(vec![doc.clone()])))
            .unwrap()
            .success
    );
    assert_eq!(graph_references(&corpus), expected, "document re-extracted");

    let charts = corpus.join("web/charts.js");
    fs::write(
        &charts,
        format!("{CHARTS_TOKEN}export function palette() {{ return 'dark'; }}\n"),
    )
    .unwrap();
    assert!(
        watch::rebuild(&corpus, &options(Some(vec![charts])))
            .unwrap()
            .success
    );
    assert_eq!(graph_references(&corpus), expected, "code re-extracted");
}

#[test]
fn bare_function_mention_in_a_sibling_section_needs_its_own_evidence() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TWO),
        (
            "docs/guide.md",
            "# Charts\n\n`palette()` configures the theme.\n\n# Token notes\n\nThe API key travels as the `token` query parameter.\n",
        ),
    ]);
    let palette = node(&r, "palette()", "charts.js");
    assert!(has(&r, &node(&r, "Charts", ""), &palette));
    assert!(cited_by(&r, &node(&r, "Token notes", "")).is_empty());
    // A nested section is licensed by its parent's evidence.
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TWO),
        (
            "docs/guide.md",
            "# Charts\n\n`palette()` configures the theme.\n\n## Colors\n\nReads `palette` for the current scheme.\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Colors", ""),
        &node(&r, "palette()", "charts.js")
    ));
}

#[test]
fn pascal_case_in_a_lowercase_convention_language_needs_evidence() {
    let r = extract_files(&[
        ("build.py", "def Token():\n    pass\n"),
        ("notes.md", "# Notes\n\n`Token` builds the response.\n"),
    ]);
    assert!(cited_by(&r, &node(&r, "Notes", "")).is_empty());
    let r = extract_files(&[
        ("build.py", "def Token():\n    pass\n"),
        (
            "notes.md",
            "# Notes\n\nSee `build.py`. `Token` builds the response.\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Notes", ""),
        &node(&r, "Token()", "build.py")
    ));
}

#[test]
fn file_span_is_evidence_but_not_a_doc_file_edge() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/span.md",
            "# Span\n\n- `web/charts.js` uses `token` to read styles.\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Span", ""),
        &node(&r, "token()", "charts.js")
    ));
    assert_eq!(references(&r).len(), 1, "a span is evidence, not a link");
}

#[test]
fn cited_file_fallback_respects_explicit_relative_discipline() {
    let sources = HashSet::from(["web/charts.js".to_owned()]);
    assert_eq!(
        match_cited_file_any_form(
            "../web/charts.js",
            "/other/docs/guide.md",
            &sources,
            false,
            None
        ),
        None
    );
    assert_eq!(
        match_cited_file_any_form(
            "../web/charts.js",
            "/repo/docs/guide.md",
            &sources,
            true,
            None
        ),
        Some("web/charts.js".to_owned())
    );
}

#[test]
fn escaping_citation_does_not_match_in_corpus_file() {
    let sources = HashSet::from(["web/charts.js".to_owned()]);
    assert_eq!(
        match_cited_file_any_form(
            "../../outside/web/charts.js",
            "/repo/docs/guide.md",
            &sources,
            true,
            Some(Path::new("/repo")),
        ),
        None
    );
}

#[test]
fn source_file_link_in_heading_does_not_license_sibling_heading() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/guide.md",
            "# Charts\n\nSee [charts](../web/charts.js).\n\n# Authentication\n\nSends `token` for auth.\n",
        ),
    ]);
    assert!(!has(
        &r,
        &node(&r, "Authentication", ""),
        &node(&r, "token()", "charts.js")
    ));
}

#[test]
fn missing_source_link_does_not_reference_other_files() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        ("docs/guide.md", "# Guide\n\nSee [charts](web/charts.js).\n"),
    ]);
    assert!(!has(
        &r,
        &node(&r, "guide.md", ""),
        &node(&r, "charts.js", "charts.js")
    ));
}

#[test]
fn reference_style_use_licenses_its_own_section() {
    // #4806: the use carries the evidence, not the definition.
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/guide.md",
            "# Charts\n\nSee [charts][source]. Uses `token`.\n\n# Authentication\n\n[source]: ../web/charts.js\n",
        ),
    ]);
    assert!(has(
        &r,
        &node(&r, "Charts", ""),
        &node(&r, "token()", "charts.js")
    ));
    assert!(has(
        &r,
        &node(&r, "guide.md", ""),
        &node(&r, "charts.js", "charts.js")
    ));
}

#[test]
fn reference_definition_section_does_not_license_bare_mention() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/guide.md",
            "# Charts\n\nUses `token`.\n\n# Authentication\n\nSends `token` for auth.\n\n[source]: ../web/charts.js\n",
        ),
    ]);
    assert!(!has(
        &r,
        &node(&r, "Authentication", ""),
        &node(&r, "token()", "charts.js")
    ));
}

#[test]
fn reference_style_use_shared_by_multiple_sections() {
    let r = extract_files(&[
        ("web/charts.js", CHARTS_TOKEN),
        (
            "docs/guide.md",
            "# Charts\n\nSee [charts][source]. Uses `token`.\n\n# Token notes\n\nAlso [charts][source]. Sends `token`.\n\n[source]: ../web/charts.js\n",
        ),
    ]);
    let token = node(&r, "token()", "charts.js");
    assert!(has(&r, &node(&r, "Charts", ""), &token));
    assert!(has(&r, &node(&r, "Token notes", ""), &token));
}
