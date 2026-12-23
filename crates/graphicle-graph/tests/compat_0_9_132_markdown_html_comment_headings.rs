// Adapted from Graphify 0.9.132 (b3ed6ff4, #6167), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_markdown_html_comment_headings.py
//! A heading line inside an HTML comment block (`<!--` to the line holding
//! `-->`) is not a heading: the extractor makes no node of it and the
//! section around it runs past the comment.
use graphicle::extractors::markdown::extract_markdown;
use graphicle::sections::{DEFAULT_MAX_CHARS, read_section};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const DOC: &str = "# Guide\n\n## Install\n\nRun the installer.\n\n<!--\n## Old manual steps\nThese are obsolete.\n```\n-->\n\nMore install notes that belong to Install.\n\n## Usage\n\nUse it.\n";

fn write(text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("guide.md");
    fs::write(&path, text).unwrap();
    (dir, path)
}

fn headings(path: &Path) -> Vec<(String, String)> {
    extract_markdown(path).unwrap()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["node_kind"] == "heading")
        .map(|n| {
            (
                n["source_location"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn with_name(n: &Value, path: &Path) -> Value {
    let mut n = n.clone();
    n["source_file"] = json!(path.file_name().unwrap().to_str().unwrap());
    n
}

#[test]
fn heading_inside_a_comment_is_not_a_node() {
    // The stray ``` inside the comment must not open a fence either.
    let (_d, path) = write(DOC);
    assert_eq!(
        headings(&path),
        pairs(&[("L1", "Guide"), ("L3", "Install"), ("L15", "Usage")])
    );
}

#[test]
fn section_runs_past_a_commented_heading() {
    let (_d, path) = write(DOC);
    let result = extract_markdown(&path).unwrap();
    let node = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == "Install")
        .unwrap();
    let section = read_section(
        &with_name(node, &path),
        path.parent().unwrap(),
        DEFAULT_MAX_CHARS,
    )
    .unwrap();
    assert_eq!((section.start, section.end), (3, 13));
    assert!(
        section
            .text
            .contains("More install notes that belong to Install.")
    );
}

#[test]
fn comment_block_boundaries() {
    for (text, expected) in [
        ("<!-- one-line comment -->\n## Real\n", ("L2", "Real")),
        ("<!-->\n## Real\n", ("L2", "Real")),
        ("<!--->\n## Real\n", ("L2", "Real")),
        ("<!-- open\n## Hidden -->\n## Real\n", ("L3", "Real")),
        ("    <!--\n## Real\n", ("L2", "Real")),
        ("Text with <!-- inline\n## Real\n-->\n", ("L2", "Real")),
        ("```\n<!--\n```\n## Real\n", ("L4", "Real")),
    ] {
        let (_d, path) = write(text);
        assert_eq!(headings(&path), pairs(&[expected]), "{text:?}");
    }
}

#[test]
fn every_heading_outside_comments_is_readable() {
    let (_d, path) = write(DOC);
    for n in extract_markdown(&path).unwrap()["nodes"]
        .as_array()
        .unwrap()
    {
        let section = read_section(
            &with_name(n, &path),
            path.parent().unwrap(),
            DEFAULT_MAX_CHARS,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!section.moved, "{n}");
    }
}

// Graphify 0.9.132 (b67c9144, #6072), upstream
// tests/test_markdown_code_spans.py: an author-declared predicate on a
// wikilink (`is_a:: [[Note]]`) is kept on the page's one `references`
// edge, even after an earlier plain link to the same page.
#[test]
fn declared_wikilink_predicates_survive_an_earlier_plain_link() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("Note.md"), "# Note").unwrap();
    let doc = root.join("index.md");
    fs::write(
        &doc,
        "See [[Note]].\n- is_a::[[Note|alias]]\n- Derived-From:: [[Note]]\nExample: ignored::[[Note]]\n```\n- fenced::[[Note]]\n```\n",
    )
    .unwrap();
    let result = extract_markdown(&doc).unwrap();
    let refs = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .collect::<Vec<_>>();
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert_eq!(
        refs[0]["declared_predicates"],
        json!([
            {"predicate": "is_a", "source_location": "L2"},
            {"predicate": "Derived-From", "source_location": "L3"},
        ])
    );
}

// A declaration labels a wikilink on a body line only (b67c9144): in the
// frontmatter and in a heading's title the link is a plain reference.
#[test]
fn a_heading_or_frontmatter_wikilink_declares_no_predicate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["Front.md", "Head.md", "Body.md"] {
        fs::write(root.join(name), "# T").unwrap();
    }
    let doc = root.join("index.md");
    fs::write(
        &doc,
        "---\nup:: [[Front]]\n---\n## part_of:: [[Head]]\npart_of:: [[Body]]\n",
    )
    .unwrap();
    let result = extract_markdown(&doc).unwrap();
    let declared = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                e["source_location"].as_str().unwrap().to_string(),
                e.get("declared_predicates").cloned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        declared,
        [
            ("L2".to_string(), None),
            ("L4".to_string(), None),
            (
                "L5".to_string(),
                Some(json!([{"predicate": "part_of", "source_location": "L5"}]))
            ),
        ]
    );
}
