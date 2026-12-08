// Adapted from Graphify 0.9.110 to 0.9.123, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_markdown_sections.py,
// tests/test_section_subgraph_index.py
//! The section text read path, `get_section` / `section` (Graphify 0.9.110,
//! 0391b037; #5385; 1eafd65a): a heading node records only its line, and
//! the section it opens is read from the current file.
use graphicle::extractors::markdown::extract_markdown;
use graphicle::sections::{read_section, resolve_section_query, section_root};
use graphicle::serve_search::SearchIndex;
use graphicle::watch::{self, RebuildOptions};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const DOC: &str = "---\ntitle: Payments\ntoken: ghp_abcdefghijklmnopqrstuvwxyz0123456789\n---\n# Payments\nIntro text.\n\n## Retry policy\nRetries 3 times with backoff.\n\n```\n# not a heading\n```\n### Limits\nMax 30s.\n\n\n## Refunds\nRefunds take 5 days.\n\n";

struct Dir {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn tmp() -> Dir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    Dir { _dir: dir, root }
}

fn doc() -> (Dir, PathBuf) {
    let d = tmp();
    let p = d.root.join("design.md");
    fs::write(&p, DOC).unwrap();
    (d, p)
}

/// `_node`: the extracted node labelled `label`, its source the file name.
fn node(path: &Path, label: &str) -> Value {
    let result = extract_markdown(path).unwrap();
    let mut n = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label)
        .unwrap_or_else(|| panic!("no node {label}"))
        .clone();
    n["source_file"] = json!(path.file_name().unwrap().to_str().unwrap());
    n
}

fn read(path: &Path, label: &str, max_chars: usize) -> graphicle::sections::Section {
    read_section(&node(path, label), path.parent().unwrap(), max_chars).unwrap()
}

const MAX: usize = graphicle::sections::DEFAULT_MAX_CHARS;

#[test]
fn section_runs_to_next_heading_of_same_or_shallower_level() {
    let (_d, p) = doc();
    let s = read(&p, "Retry policy", MAX);
    assert_eq!((s.start, s.end), (8, 15));
    assert_eq!(s.text.lines().next(), Some("## Retry policy"));
    assert!(s.text.contains("# not a heading"));
    assert_eq!(s.text.lines().last(), Some("Max 30s."));
    assert!(!s.text.contains("Refunds"));
}

#[test]
fn last_sections_run_to_end_of_file() {
    let (_d, p) = doc();
    let s = read(&p, "Refunds", MAX);
    assert_eq!((s.start, s.end), (18, 19));
    assert_eq!(read(&p, "Payments", MAX).end, 19);
}

#[test]
fn page_is_the_body_without_frontmatter() {
    let (_d, p) = doc();
    let s = read(&p, "design.md", MAX);
    assert_eq!(s.start, 5);
    assert!(s.text.starts_with("# Payments"));
    assert!(!s.text.contains("ghp_"));
}

#[test]
fn edit_inside_a_section_after_indexing_is_returned_whole() {
    let (d, p) = doc();
    let n = node(&p, "Retry policy");
    fs::write(
        &p,
        DOC.replace("Max 30s.", "Max 30s.\nJitter 10%.\nCap 5 retries."),
    )
    .unwrap();
    let s = read_section(&n, &d.root, MAX).unwrap();
    assert!(!s.moved);
    assert_eq!(s.text.lines().last(), Some("Cap 5 retries."));
}

#[test]
fn heading_moved_by_an_edit_above_it_is_still_found() {
    let (d, p) = doc();
    let n = node(&p, "Refunds");
    fs::write(&p, DOC.replace("Intro text.", "Intro text.\nmore\nmore")).unwrap();
    let s = read_section(&n, &d.root, MAX).unwrap();
    assert!(s.moved);
    assert!(s.text.starts_with("## Refunds"));
    assert_eq!(s.start, 20);
}

#[test]
fn removed_heading_is_refused() {
    let (d, p) = doc();
    let n = node(&p, "Refunds");
    fs::write(&p, "# Payments\n").unwrap();
    let reason = read_section(&n, &d.root, MAX).unwrap_err();
    assert!(reason.contains("update ."), "{reason}");
}

#[test]
fn truncates_at_max_chars() {
    let (_d, p) = doc();
    let s = read(&p, "Payments", 10);
    assert!(s.truncated);
    assert_eq!(s.text.chars().count(), 10);
}

#[test]
fn secrets_in_a_section_are_redacted() {
    let d = tmp();
    let p = d.root.join("x.md");
    fs::write(
        &p,
        "# Setup\nexport GH=ghp_abcdefghijklmnopqrstuvwxyz0123456789\n",
    )
    .unwrap();
    let s = read(&p, "Setup", MAX);
    assert!(!s.text.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
}

#[test]
fn control_characters_are_stripped_but_tabs_kept() {
    let d = tmp();
    let p = d.root.join("x.md");
    fs::write(&p, "# T\nok\x1b[31mred\tkept\n").unwrap();
    let s = read(&p, "T", MAX);
    assert!(!s.text.contains('\x1b'));
    assert!(s.text.contains("\tkept"));
}

#[test]
fn path_outside_the_project_is_refused() {
    let d = tmp();
    let root = d.root.join("proj");
    fs::create_dir(&root).unwrap();
    fs::write(d.root.join("secret.md"), "# s\nkey\n").unwrap();
    let n = json!({"label": "s", "node_kind": "heading", "source_file": "../secret.md",
        "source_location": "L1"});
    let reason = read_section(&n, &root, MAX).unwrap_err();
    assert!(reason.contains("outside"), "{reason}");
    let absolute = json!({"label": "s", "node_kind": "heading",
        "source_file": d.root.join("secret.md").to_str().unwrap(), "source_location": "L1"});
    assert!(
        read_section(&absolute, &root, MAX)
            .unwrap_err()
            .contains("outside")
    );
}

#[cfg(unix)]
#[test]
fn link_out_of_the_project_is_refused() {
    let d = tmp();
    let root = d.root.join("proj");
    fs::create_dir(&root).unwrap();
    fs::write(d.root.join("secret.md"), "# s\nkey\n").unwrap();
    std::os::unix::fs::symlink(d.root.join("secret.md"), root.join("link.md")).unwrap();
    let n = json!({"label": "s", "node_kind": "heading", "source_file": "link.md",
        "source_location": "L1"});
    assert!(
        read_section(&n, &root, MAX)
            .unwrap_err()
            .contains("outside")
    );
}

#[test]
fn network_path_is_refused_before_any_read() {
    let d = tmp();
    let n = json!({"label": "s", "node_kind": "heading",
        "source_file": "//host/share/secret.md", "source_location": "L1"});
    assert!(
        read_section(&n, &d.root, MAX)
            .unwrap_err()
            .contains("outside")
    );
}

#[test]
fn code_node_is_refused() {
    let d = tmp();
    let n = json!({"label": "fn", "file_type": "code", "source_file": "x.py",
        "source_location": "L1"});
    let reason = read_section(&n, &d.root, MAX).unwrap_err();
    assert!(reason.contains("not a Markdown"), "{reason}");
}

fn graph(nodes: Vec<Value>) -> graphicle::graph::Graph {
    graphicle::paths::load_node_link_graph(&json!({
        "directed": true, "multigraph": false, "graph": {}, "nodes": nodes, "links": []
    }))
    .unwrap()
}

/// `resolve_section_query` as `(id, message)`, upstream's return shape.
fn resolve(g: &graphicle::graph::Graph, query: &str) -> (Option<String>, String) {
    let index = SearchIndex::new(g);
    match resolve_section_query(g, &index, query) {
        Ok(i) => (
            Some(g.nodes()[i].id.as_str().unwrap().to_string()),
            String::new(),
        ),
        Err(e) => (None, e),
    }
}

fn two_file_nodes() -> Vec<Value> {
    ["README.md", "docs/api.md", "docs/openapi.md"]
        .iter()
        .enumerate()
        .map(|(i, f)| {
            json!({"id": format!("n{i}"), "label": "Installation", "node_kind": "heading",
                "source_file": f, "source_location": "L3"})
        })
        .collect()
}

#[test]
fn path_scoped_query_picks_one_of_several_same_named_headings() {
    let g = graph(two_file_nodes());
    assert_eq!(
        resolve(&g, "docs/api.md::Installation").0.as_deref(),
        Some("n1")
    );
    assert_eq!(resolve(&g, "api.md::Installation").0.as_deref(), Some("n1"));
    assert_eq!(
        resolve(&g, "README.md::Installation").0.as_deref(),
        Some("n0")
    );
}

#[test]
fn bare_ambiguous_heading_points_at_the_path_scoped_form() {
    let (id, err) = resolve(&graph(two_file_nodes()), "Installation");
    assert!(id.is_none());
    assert!(err.contains("path::"), "{err}");
}

#[test]
fn heading_wins_over_a_code_symbol_of_the_same_name() {
    let mut nodes = two_file_nodes();
    nodes.extend([
        json!({"id": "cls", "label": "Installation", "file_type": "code",
            "source_file": "setup.py", "source_location": "L1"}),
        json!({"id": "cfg", "label": "Config", "file_type": "code",
            "source_file": "x.py", "source_location": "L1"}),
        json!({"id": "cfg_h", "label": "Config", "node_kind": "heading",
            "source_file": "README.md", "source_location": "L9"}),
    ]);
    assert_eq!(resolve(&graph(nodes), "Config").0.as_deref(), Some("cfg_h"));
}

#[test]
fn same_titled_headings_after_an_edit_above_are_refused_not_guessed() {
    let d = tmp();
    let p = d.root.join("api.md");
    fs::write(&p, "# A\n### Example\none\n# B\n### Example\ntwo\n").unwrap();
    let result = extract_markdown(&p).unwrap();
    let mut second = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == "Example")
        .nth(1)
        .unwrap()
        .clone();
    second["source_file"] = json!("api.md");
    let text = fs::read_to_string(&p).unwrap();
    fs::write(&p, format!("new\nlines\n{text}")).unwrap();
    let reason = read_section(&second, &d.root, MAX).unwrap_err();
    assert!(reason.contains("update ."), "{reason}");
}

#[test]
fn every_extracted_heading_is_readable() {
    let long = format!("# {}\nbody\n", "L".repeat(300));
    for text in [
        DOC,
        "---\nnote: |\n  ```\n---\n# Hidden\nx\n",
        "---\nnote: |\n  ```\n---\nx\n```\n# Real\ny\n",
        "# Step\t1\nbody\n",
        long.as_str(),
    ] {
        let d = tmp();
        let p = d.root.join("d.md");
        fs::write(&p, text).unwrap();
        for n in extract_markdown(&p).unwrap()["nodes"].as_array().unwrap() {
            let mut n = n.clone();
            n["source_file"] = json!("d.md");
            let s = read_section(&n, &d.root, MAX)
                .unwrap_or_else(|reason| panic!("{text:?}: {reason}"));
            assert!(!s.moved, "{text:?}");
        }
    }
}

#[test]
fn merged_multi_repo_node_is_refused() {
    let (d, p) = doc();
    let mut n = node(&p, "Refunds");
    n["repo"] = json!("billing");
    assert!(read_section(&n, &d.root, MAX).unwrap_err().contains("repo"));
}

#[test]
fn out_of_project_root_marker_is_not_trusted() {
    let d = tmp();
    let out = d.root.join("proj").join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let anchor = d.root.ancestors().last().unwrap().to_path_buf();
    fs::write(out.join(".graphicle_root"), anchor.to_str().unwrap()).unwrap();
    let root = section_root(&out.join("graph.json"));
    let root = root.canonicalize().unwrap();
    assert!(
        root == d.root.join("proj").canonicalize().unwrap() || root == out.canonicalize().unwrap(),
        "{}",
        root.display()
    );
}

/// `_project`: a built project holding DOC.
fn project() -> (Dir, PathBuf) {
    let d = tmp();
    let root = d.root.join("proj");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("design.md"), DOC).unwrap();
    let result = watch::rebuild(
        &root,
        &RebuildOptions {
            acquire_lock: false,
            no_cluster: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.success);
    (d, root)
}

#[test]
fn graph_json_is_unchanged_by_the_feature() {
    let (_d, root) = project();
    let g: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    assert!(
        g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n.get("end_location").is_none())
    );
}

fn run_cli(root: &Path, args: &[&str]) -> graphicle::cli::Output {
    let graph = root.join(".graphicle/graph.json");
    let mut argv = vec!["section".to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    argv.extend(["--graph".to_string(), graph.to_str().unwrap().to_string()]);
    graphicle::cli::run(&argv)
}

#[test]
fn cli_section_prints_the_section() {
    let (_d, root) = project();
    let out = run_cli(&root, &["Retry policy"]);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.contains("design.md:L8-L15"), "{}", out.stdout);
    assert!(out.stdout.contains("Max 30s."));
    assert!(!out.stdout.contains("Refunds take"));
    let capped = run_cli(&root, &["Retry policy", "--max-chars", "5"]);
    assert_eq!(capped.exit_code, 0, "{}", capped.stderr);
    assert!(capped.stdout.contains("Truncated"), "{}", capped.stdout);
}

#[test]
fn cli_section_unknown_heading_exits_not_found() {
    let (_d, root) = project();
    assert_eq!(run_cli(&root, &["No such heading"]).exit_code, 4);
}

#[test]
fn mcp_get_section_and_get_node_hint() {
    let (_d, root) = project();
    let gp = root.join(".graphicle/graph.json");
    let ctx =
        graphicle::serve::GraphContext::new(graphicle::serve::load_graph(&gp).unwrap()).unwrap();
    let call = |tool: &str, args: Value| {
        graphicle::serve::call_graph_tool(&ctx, tool, &args, Some(&gp)).unwrap()
    };
    let text = call("get_section", json!({"label": "Limits"}));
    assert!(
        text.starts_with("Section: Limits  [design.md:L14-L15]"),
        "{text}"
    );
    assert!(text.contains("Max 30s."));
    let scoped = call("get_section", json!({"label": "design.md::Refunds"}));
    assert!(scoped.contains("Refunds take 5 days."), "{scoped}");
    let node = call("get_node", json!({"label": "Limits"}));
    assert!(node.contains("get_section returns"), "{node}");
    let tools = graphicle::serve::tools_list();
    assert!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "get_section")
    );
}

// test_section_subgraph_index.py: the retry runs on its own graph and index
// here, so the cache-sharing cases have no counterpart; the resolution
// outcomes are kept.

fn index_graph() -> Vec<Value> {
    let mut nodes = vec![
        json!({"id": "readme_intro", "label": "Intro", "node_kind": "heading",
            "source_file": "README.md", "source_location": "L1"}),
        json!({"id": "deploy_sh", "label": "deploy.sh", "file_type": "code",
            "source_file": "deploy.sh"}),
        json!({"id": "deploy_sh_rationale", "label": "deploy.sh rationale",
            "file_type": "rationale", "source_file": "deploy.sh"}),
    ];
    for i in 0..50 {
        nodes.push(
            json!({"id": format!("filler_{i}"), "label": format!("filler {i}"),
            "file_type": "code", "source_file": format!("f{i}.py")}),
        );
    }
    nodes
}

#[test]
fn non_section_query_is_answered_and_heading_still_resolves() {
    let g = graph(index_graph());
    // The same answer from a graph whose index has already answered.
    let warm = graph(index_graph());
    let _ = resolve(&warm, "filler 7");
    assert_eq!(resolve(&warm, "deploy"), resolve(&g, "deploy"));
    assert_eq!(resolve(&g, "Intro").0.as_deref(), Some("readme_intro"));
}

#[test]
fn retry_cannot_override_exact_non_section_id() {
    let mut nodes = index_graph();
    nodes.push(json!({"id": "Intro", "label": "Introduction class", "source_file": "intro.py"}));
    assert_eq!(
        resolve(&graph(nodes), "Intro"),
        (Some("Intro".into()), String::new())
    );
}

#[test]
fn retry_reports_ambiguity_among_sections() {
    let mut nodes = index_graph();
    nodes[0]["label"] = json!("Intro to deployment");
    nodes.push(json!({"id": "intro_class", "label": "Intro", "source_file": "intro.py"}));
    nodes.push(
        json!({"id": "guide_intro", "label": "Introduction", "node_kind": "heading",
        "source_file": "guide.md", "source_location": "L1"}),
    );
    let (id, message) = resolve(&graph(nodes), "Intro");
    assert!(id.is_none(), "{id:?}");
    assert!(message.contains("Ambiguous"), "{message}");
    assert!(message.contains("README.md"), "{message}");
    assert!(message.contains("guide.md"), "{message}");
}
