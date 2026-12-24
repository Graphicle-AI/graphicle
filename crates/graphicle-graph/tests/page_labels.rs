//! Names from a repository are text in the pages Graphicle writes, for the
//! browser and for Mermaid, which decodes a diagram once more and draws its
//! labels as HTML; the libraries the pages load are pinned.
use serde_json::json;
use std::fs;

const LABELS: [&str; 9] = [
    "<img src=//h/a>",
    "&lt;img src=//h/b&gt;",
    "&#60;img src=//h/c&#62;",
    "#lt;img src=//h/d#gt;",
    "&amp;lt;img src=//h/e&amp;gt;",
    "<a href=//h>\"f\" 'g' `h`</a>",
    "\u{fb02}\u{b0}lt\u{b6}\u{df}img src=//h/i\u{fb02}\u{b0}gt\u{b6}\u{df}",
    "---><script>j()</script>",
    "--!><script>k()</script>",
];

/// The page for a graph of `LABELS`, each the name of a node, a file, a
/// relation and a community too.
fn page() -> String {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let (mut nodes, mut links, mut names) = (vec![], vec![], json!({}));
    for (i, label) in LABELS.iter().enumerate() {
        for (id, name) in [(format!("a{i}"), *label), (format!("b{i}"), "plain")] {
            nodes.push(
                json!({"id": id, "label": name, "file_type": "code", "community": i,
                "source_file": format!("src/{label}.py")}),
            );
        }
        links.push(json!({"source": format!("a{i}"), "target": format!("b{i}"),
            "relation": label, "confidence": "EXTRACTED"}));
        names[i.to_string()] = json!(label);
    }
    let graph = json!({"directed": false, "multigraph": false, "graph": {},
        "nodes": nodes, "links": links});
    fs::write(out.join("graph.json"), graph.to_string()).unwrap();
    fs::write(out.join(".graphicle_labels.json"), names.to_string()).unwrap();
    let options = graphicle::callflow_html::CallflowOptions {
        project: Some(dir.path().to_string_lossy().into_owned()),
        output: Some(dir.path().join("page.html").to_string_lossy().into_owned()),
        max_sections: 20,
        ..Default::default()
    };
    let written =
        graphicle::callflow_html::write_callflow_html(&options, Some("2026-12-24")).unwrap();
    fs::read_to_string(written.path).unwrap()
}

/// One decoding of character references, as the browser's of the page and
/// Mermaid's of a label.
fn decode(text: &str) -> String {
    let reference = regex::Regex::new("&(#[0-9]+|#x[0-9A-Fa-f]+|lt|gt|amp|quot);").unwrap();
    reference
        .replace_all(text, |c: &regex::Captures<'_>| match &c[1] {
            "lt" => "<".to_string(),
            "gt" => ">".to_string(),
            "amp" => "&".to_string(),
            "quot" => "\"".to_string(),
            number => {
                let code = match number.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => number[1..].parse(),
                };
                char::from_u32(code.unwrap()).unwrap().to_string()
            }
        })
        .into_owned()
}

#[test]
fn a_label_reaches_mermaid_as_text() {
    let page = page();
    let diagrams: Vec<&str> = page
        .split("<div class=\"mermaid\">")
        .skip(1)
        .map(|rest| rest.split("</div>").next().unwrap())
        .collect();
    assert!(diagrams.len() > 1, "{}", diagrams.len());
    // What Mermaid reads: the page's text, decoded once.
    let read: String = diagrams.iter().map(|diagram| decode(diagram)).collect();
    let ours = ["<br/>", "<small>", "</small>", "-->", "-.->"];
    let rest = ours.iter().fold(read.clone(), |t, own| t.replace(own, ""));
    assert!(!rest.contains(['<', '>']), "{rest}");
    // Drawing a label decodes it once more: the name stands there as text.
    for (drawn, name) in [
        ("&lt;img src=//h/a&gt;", "<img src=//h/a>"),
        ("&amp;lt;img src=//h/b&amp;gt;", "&lt;img src=//h/b&gt;"),
        ("&amp;60;img src=//h/c&amp;62;", "&60;img src=//h/c&62;"),
        ("lt;img src=//h/dgt;", "lt;img src=//h/dgt;"),
        (
            "&lt;a href=//h&gt;'f' 'g' h&lt;/a&gt;",
            "<a href=//h>'f' 'g' h</a>",
        ),
    ] {
        assert!(read.contains(drawn), "{drawn}\n{read}");
        assert_eq!(decode(drawn), name);
    }
}

#[test]
fn a_name_does_not_end_a_comment_or_start_markup() {
    let page = page();
    for comment in page.split("<!--").skip(1) {
        let comment = comment.split("-->").next().unwrap();
        assert!(!comment.contains(['<', '>']), "{comment}");
    }
    // The page's own two scripts and nothing of the names.
    assert_eq!(page.matches("<script").count(), 2);
    assert_eq!(page.matches("<img").count(), 0);
    assert_eq!(page.matches("<a href=//").count(), 0);
    for name in ["---><script>", "--!><script>", "a-", "-----"] {
        let safe = graphicle::dispatch(&json!({"operation": "callflow",
            "function": "html_comment_text", "args": [name]}))
        .unwrap()
        .to_string();
        assert!(!safe.contains("--") && !safe.contains(['<', '>']), "{safe}");
    }
}

#[test]
fn labels_are_drawn_without_markup_of_their_own() {
    let page = page();
    assert!(page.contains("securityLevel: 'strict'"));
    assert!(
        page.contains("dompurifyConfig: { ALLOWED_TAGS: ['br', 'p', 'small'], ALLOWED_ATTR: [] }")
    );
    assert!(!page.contains("'loose'"));
}

#[test]
fn the_pages_load_pinned_libraries() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.json");
    fs::write(
        &graph,
        json!({"nodes": [{"id": "a", "label": "a", "source_file": "src/a.py"}], "links": []})
            .to_string(),
    )
    .unwrap();
    let tree = dir.path().join("tree.html");
    graphicle::tree_html::write_tree_html(&graph, &tree, None, 200, None).unwrap();
    let script = regex::Regex::new("<script[^>]*src=\"([^\"]+)\"([^>]*)>").unwrap();
    let version = regex::Regex::new("@[0-9]+\\.[0-9]+\\.[0-9]+/").unwrap();
    for (html, name) in [
        (page(), "mermaid"),
        (fs::read_to_string(tree).unwrap(), "d3"),
    ] {
        let found: Vec<_> = script.captures_iter(&html).collect();
        assert_eq!(found.len(), 1, "{name}");
        assert!(found[0][1].contains(name), "{}", &found[0][1]);
        assert!(version.is_match(&found[0][1]), "{}", &found[0][1]);
        assert!(found[0][2].contains("integrity=\"sha384-"), "{name}");
        assert!(found[0][2].contains("crossorigin=\"anonymous\""), "{name}");
    }
}
