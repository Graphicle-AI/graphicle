// Adapted from Graphify 0.9.122 (87ee523d, #5553 #5554 #5555 #5557) and
// 0.9.124 (bdac4327, #5579), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_liquid_extractor.py
//! A `.liquid` file inside a Shopify theme composes the theme: sections
//! render snippets, templates reference sections, assets and translation
//! keys, settings, metafields, custom elements and CSS classes. The
//! extractor is gated on a theme root (a `layout/theme.liquid` ancestor),
//! because Jekyll and Eleventy use `.liquid` with other semantics.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::liquid::{extract_liquid, strip_liquid};
use graphicle::ids::make_id;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A synthetic theme (always with `layout/theme.liquid`) under `base/theme`.
fn theme(base: &Path, files: &[(&str, &str)]) -> PathBuf {
    let root = base.join("theme");
    fs::create_dir_all(&root).unwrap();
    let mut all: BTreeMap<&str, &str> =
        BTreeMap::from([("layout/theme.liquid", "{{ content_for_layout }}\n")]);
    all.extend(files.iter().copied());
    for (rel, body) in all {
        write(&root.join(rel), body);
    }
    root
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}
fn p(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}
fn options(root: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.to_path_buf()),
        parallel: false,
        ..Default::default()
    }
}

fn run(root: &Path, rel: &str) -> Value {
    let result = extract_liquid(&root.join(rel));
    assert!(result.get("error").is_none(), "{result}");
    result
}

/// The edges leaving the file.
fn edges(root: &Path, rel: &str) -> Vec<Value> {
    let fid = make_id([p(&root.join(rel))]);
    arr(&run(root, rel)["edges"])
        .into_iter()
        .filter(|e| s(&e["source"]) == fid)
        .collect()
}

/// (relation, target path or node id, location) per EXTRACTED edge, in order.
fn targets(root: &Path, rel: &str) -> Vec<(String, String, String)> {
    edges(root, rel)
        .into_iter()
        .filter(|e| e["confidence"] == "EXTRACTED")
        .map(|e| {
            let label = match e["target_file"].as_str() {
                Some(tf) => Path::new(tf)
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                None => s(&e["target"]),
            };
            (s(&e["relation"]), label, s(&e["source_location"]))
        })
        .collect()
}

fn t3(r: &str, l: &str, loc: &str) -> (String, String, String) {
    (r.into(), l.into(), loc.into())
}

fn nodes_by_id(result: &Value) -> BTreeMap<String, Value> {
    arr(&result["nodes"])
        .into_iter()
        .map(|n| (s(&n["id"]), n))
        .collect()
}

/// (ref_kind, label, location) per AMBIGUOUS edge, in order.
fn unresolved(root: &Path, rel: &str) -> Vec<(String, String, String)> {
    let result = run(root, rel);
    let nodes = nodes_by_id(&result);
    let mut out = vec![];
    for e in arr(&result["edges"]) {
        if e["confidence"] != "AMBIGUOUS" {
            continue;
        }
        let node = &nodes[&s(&e["target"])];
        assert_eq!(node["unresolved"], true);
        assert!(e["confidence_score"].as_f64().unwrap() < 0.5);
        assert!(e.get("target_file").is_none());
        out.push((
            s(&node["ref_kind"]),
            s(&node["label"]),
            s(&e["source_location"]),
        ));
    }
    out
}

fn fixture(base: &Path, broken: bool) -> PathBuf {
    let root = base.join("theme");
    let files: &[(&str, &str)] = if broken {
        &[
            ("layout/theme.liquid", "{{ content_for_layout }}\n"),
            (
                "locales/en.default.json",
                "/* generated */\n{\n  \"general\": {\n    \"ok\": \"OK\"\n  }\n}\n",
            ),
            (
                "sections/main.liquid",
                "{% render 'missing-card' %}\n{{ 'missing.css' | asset_url }}\n{{ 'missing.key' | t }}\n{{ 'general.ok' | t }}\n",
            ),
        ]
    } else {
        &[
            (
                "layout/theme.liquid",
                "{% sections 'header-group' %}\n{{ content_for_layout }}\n",
            ),
            (
                "sections/featured.liquid",
                "<section>\n  {% render 'card' %}\n</section>\n",
            ),
            (
                "sections/header-group.json",
                "{\n  \"sections\": {},\n  \"order\": []\n}\n",
            ),
            ("snippets/card.liquid", "<div class=\"card\"></div>\n"),
            (
                "templates/index.json",
                "/*\n * ------------------------------------------------------------\n * IMPORTANT: The contents of this file are auto-generated.\n * ------------------------------------------------------------\n */\n{\n  \"sections\": {\n    \"main\": {\n      \"type\": \"featured\",\n      \"settings\": {}\n    }\n  },\n  \"order\": [\"main\"]\n}\n",
            ),
        ]
    };
    for (rel, body) in files {
        write(&root.join(rel), body);
    }
    root
}

fn liquid_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "liquid") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn graph_of(files: &[PathBuf], root: &Path) -> graphicle::graph::Graph {
    let mut data = extract(files, &options(root)).unwrap();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    graphicle::build_from_json(&mut data, true, None, &mut diagnostics).unwrap()
}

fn affected_sources(graph: &graphicle::graph::Graph, seed: &str) -> BTreeSet<String> {
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    graphicle::affected::affected_nodes(graph, seed, &relations, 2)
        .unwrap()
        .into_iter()
        .map(|h| {
            let i = graph.node_index(&json!(h.node_id)).unwrap();
            s(graph.nodes()[i]
                .attributes
                .get("source_file")
                .unwrap_or(&Value::Null))
        })
        .collect()
}

fn node_id_where(graph: &graphicle::graph::Graph, f: impl Fn(&Value, &Value) -> bool) -> String {
    graph
        .nodes()
        .iter()
        .find(|n| {
            f(
                n.attributes.get("label").unwrap_or(&Value::Null),
                n.attributes.get("source_file").unwrap_or(&Value::Null),
            )
        })
        .map(|n| s(&n.id))
        .unwrap()
}

#[test]
fn liquid_registered() {
    assert!(graphicle::extractors::registered_languages().contains(&"liquid"));
    assert_eq!(
        graphicle::extract::get_extractor(Path::new("/x/a.liquid")).as_deref(),
        Some("liquid")
    );
    assert_eq!(
        graphicle::analyze::file_category("sections/a.liquid"),
        "code"
    );
}

#[test]
fn tracer_render_reaches_affected() {
    let (_d, base) = tmp();
    let root = fixture(&base, false);
    let graph = graph_of(&liquid_files(&root), &root);
    let seed = node_id_where(&graph, |label, source| {
        s(source).ends_with("snippets/card.liquid") && label == "card.liquid"
    });
    let sources = affected_sources(&graph, &seed);
    assert!(
        sources
            .iter()
            .any(|s| s.ends_with("sections/featured.liquid")),
        "{sources:?}"
    );
}

#[test]
fn render_variants_and_whitespace_control() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("snippets/card.liquid", ""),
            (
                "sections/a.liquid",
                "{% render 'card' %}\n{%- render 'card', product: p -%}\n{% render 'card' with x as y %}\n{% render \"card\" for items as item %}\n",
            ),
        ],
    );
    let expected: Vec<_> = (1..=4)
        .map(|n| t3("imports", "snippets/card.liquid", &format!("L{n}")))
        .collect();
    assert_eq!(targets(&root, "sections/a.liquid"), expected);
}

#[test]
fn include_section_sections() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("snippets/legacy.liquid", ""),
            ("sections/banner.liquid", ""),
            ("sections/header-group.json", "{}"),
            (
                "sections/a.liquid",
                "{% include 'legacy' %}\n{% section 'banner' %}\n{% sections 'header-group' %}\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![
            t3("imports", "snippets/legacy.liquid", "L1"),
            t3("imports", "sections/banner.liquid", "L2"),
            t3("imports", "sections/header-group.json", "L3"),
        ]
    );
    let json_id = make_id([p(&root.join("sections/header-group.json"))]);
    assert!(nodes_by_id(&run(&root, "sections/a.liquid")).contains_key(&json_id));
}

#[test]
fn content_for_block_and_schema_blocks() {
    let (_d, base) = tmp();
    let schema = json!({"name": "S", "blocks": [{"type": "slide"}, {"type": "@app"}, {"type": "local", "name": "Local"}]}).to_string();
    let body = format!(
        "{{% content_for 'block', type: 'other', id: 's1' %}}\n{{% content_for 'blocks' %}}\n{{% schema %}}\n{schema}\n{{% endschema %}}\n"
    );
    let root = theme(
        &base,
        &[
            ("blocks/slide.liquid", ""),
            ("blocks/other.liquid", ""),
            ("sections/a.liquid", &body),
        ],
    );
    let t = targets(&root, "sections/a.liquid");
    assert_eq!(
        t.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
        ["blocks/other.liquid", "blocks/slide.liquid"]
    );
    assert!(t.iter().all(|x| x.0 == "imports"));
}

#[test]
fn invalid_schema_json_does_not_raise() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "sections/a.liquid",
            "{% schema %}\n{ not json\n{% endschema %}\n",
        )],
    );
    assert_eq!(targets(&root, "sections/a.liquid"), vec![]);
}

#[test]
fn asset_url_with_query_or_fragment_resolves_the_file() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/font.eot", ""),
            (
                "sections/a.liquid",
                "{{ 'font.eot?#iefix' | asset_url }}\n{{ 'gone.svg#frag' | asset_url }}\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![t3("references", "assets/font.eot", "L1")]
    );
    let labels: Vec<String> = arr(&run(&root, "sections/a.liquid")["nodes"])
        .iter()
        .filter(|n| n["unresolved"] == true)
        .map(|n| s(&n["label"]))
        .collect();
    assert_eq!(labels, ["assets/gone.svg"]);
}

#[test]
fn asset_url() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/base.css", ""),
            ("assets/theme.js.liquid", ""),
            (
                "sections/a.liquid",
                "{{ 'base.css' | asset_url }}\n{{ 'theme.js' | asset_url }}\n{{ 'gone.css' | asset_url }}\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![
            t3("references", "assets/base.css", "L1"),
            t3("references", "assets/theme.js.liquid", "L2"),
        ]
    );
}

fn locale() -> String {
    json!({
        "general": {"cart": "Cart"},
        "products": {"count": {"one": "1 item", "other": "{{ n }} items"}},
        "shopify": {"checkout": {"x": "y"}},
    })
    .to_string()
}

fn rel_locs(t: &[(String, String, String)]) -> Vec<(String, String)> {
    t.iter().map(|(r, _, l)| (r.clone(), l.clone())).collect()
}
fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn translation_keys() {
    let (_d, base) = tmp();
    let locale_text = format!("/* generated */\n{}", locale());
    let root = theme(
        &base,
        &[
            ("locales/en.default.json", &locale_text),
            (
                "sections/a.liquid",
                "{{ 'general.cart' | t }}\n{{- 'products.count' | t: count: n -}}\n{{ 'general.cart' | translate }}\n{{ 'x' | times: 2 }}\n{{ 'general.cart' | truncate: 3 }}\n{{ 'shopify.checkout.x' | t }}\n{{ 'general.missing' | t }}\n",
            ),
        ],
    );
    assert_eq!(
        rel_locs(&targets(&root, "sections/a.liquid")),
        pairs(&[
            ("references", "L1"),
            ("references", "L2"),
            ("references", "L3")
        ])
    );
    let result = run(&root, "sections/a.liquid");
    let keys: BTreeMap<String, Value> = arr(&result["nodes"])
        .into_iter()
        .filter(|n| n["file_type"] == "concept" && n["unresolved"] != true)
        .map(|n| (s(&n["label"]), n))
        .collect();
    assert_eq!(
        keys.keys().cloned().collect::<Vec<_>>(),
        ["general.cart", "products.count"]
    );
    assert_eq!(
        s(&keys["general.cart"]["id"]),
        make_id(["liquid_t", "general.cart"])
    );
}

#[test]
fn translation_keys_with_line_comments_in_the_locale() {
    let (_d, base) = tmp();
    let locale = "// Do not edit, generated file\n{\n  /* section */\n  \"general\": {\"cart\": \"Cart\", \"link\": \"https://example.com/a // b\"}, // trailing\n  \"q\": {\"say\": \"He said \\\"hi\\\" // not a comment\"}\n}\n";
    let root = theme(
        &base,
        &[
            ("locales/en.default.json", locale),
            (
                "sections/a.liquid",
                "{{ 'general.cart' | t }}\n{{ 'general.link' | t }}\n{{ 'q.say' | t }}\n",
            ),
        ],
    );
    assert_eq!(
        rel_locs(&targets(&root, "sections/a.liquid")),
        pairs(&[
            ("references", "L1"),
            ("references", "L2"),
            ("references", "L3")
        ])
    );
}

#[test]
fn asset_edges_survive_the_build_when_siblings_share_a_stem() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/app.css", "a{}\n"),
            ("assets/app.js", "var x = 1;\n"),
            (
                "sections/a.liquid",
                "{{ 'app.css' | asset_url }}\n{{ 'app.js' | asset_url }}\n",
            ),
        ],
    );
    let files: Vec<PathBuf> = [
        "assets/app.css",
        "assets/app.js",
        "layout/theme.liquid",
        "sections/a.liquid",
    ]
    .iter()
    .map(|r| root.join(r))
    .collect();
    let mut data = extract(&files, &ExtractOptions::default()).unwrap();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    let graph = graphicle::build_from_json(&mut data, true, Some(&root), &mut diagnostics).unwrap();
    let mut reached = BTreeSet::new();
    for (i, node) in graph.nodes().iter().enumerate() {
        if !s(node.attributes.get("source_file").unwrap_or(&Value::Null)).ends_with("a.liquid") {
            continue;
        }
        for (_, v, _) in graph.out_edges(i) {
            let sf = s(graph.nodes()[v]
                .attributes
                .get("source_file")
                .unwrap_or(&Value::Null));
            reached.insert(
                Path::new(&sf)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    assert!(
        reached.contains("app.css") && reached.contains("app.js"),
        "{reached:?}"
    );
}

#[test]
fn translation_needs_exactly_one_default_locale() {
    let (_d, base) = tmp();
    let l = locale();
    let root = theme(
        &base,
        &[
            ("locales/en.default.json", &l),
            ("locales/fr.default.json", &l),
            ("sections/a.liquid", "{{ 'general.cart' | t }}\n"),
        ],
    );
    assert_eq!(targets(&root, "sections/a.liquid"), vec![]);
    let root2 = theme(
        &base.join("none"),
        &[("sections/a.liquid", "{{ 'general.cart' | t }}\n")],
    );
    assert_eq!(targets(&root2, "sections/a.liquid"), vec![]);
}

#[test]
fn liquid_tag_block() {
    let (_d, base) = tmp();
    let l = locale();
    let root = theme(
        &base,
        &[
            ("snippets/card.liquid", ""),
            ("assets/base.css", ""),
            ("locales/en.default.json", &l),
            (
                "sections/a.liquid",
                "{%- liquid\n  assign x = 1\n  render 'card'\n  echo 'general.cart' | t\n  assign u = 'base.css' | asset_url\n  # render 'card'\n  comment\n    render 'card'\n  endcomment\n-%}\n",
            ),
        ],
    );
    assert_eq!(
        rel_locs(&targets(&root, "sections/a.liquid")),
        pairs(&[
            ("imports", "L3"),
            ("references", "L4"),
            ("references", "L5")
        ])
    );
}

#[test]
fn dynamic_names_make_no_edge_and_no_node() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("snippets/card.liquid", ""),
            (
                "sections/a.liquid",
                "{% render some_var %}\n{% render block %}\n{% include var %}\n",
            ),
        ],
    );
    let result = run(&root, "sections/a.liquid");
    assert_eq!(result["edges"], json!([]));
    assert_eq!(arr(&result["nodes"]).len(), 1);
}

#[test]
fn masked_regions_make_no_edge_and_keep_lines() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("snippets/card.liquid", ""),
            (
                "sections/a.liquid",
                "{% comment %}\n{% render 'card' %}\n{% endcomment %}\n{%- comment -%}{% render 'card' %}{%- endcomment -%}\n{% # render 'card' %}\n{% doc %}\n  @example\n  {% render 'card' %}\n{% enddoc %}\n{% raw %}{% render 'card' %}{% endraw %}\n{% comment %}{% comment %}x{% endcomment %}{% render 'card' %}{% endcomment %}\n{% render 'card' %}\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![t3("imports", "snippets/card.liquid", "L12")]
    );
}

#[test]
fn file_outside_a_theme_yields_only_its_file_node() {
    let (_d, base) = tmp();
    let file = base.join("site/_includes/a.liquid");
    write(&file, "{% render 'card' %}{% include 'x' %}");
    write(&base.join("site/snippets/card.liquid"), "");
    let result = extract_liquid(&file);
    assert_eq!(result["edges"], json!([]));
    assert_eq!(
        arr(&result["nodes"])
            .iter()
            .map(|n| s(&n["label"]))
            .collect::<Vec<_>>(),
        ["a.liquid"]
    );
}

#[test]
fn path_traversal_gets_no_edge() {
    let (_d, base) = tmp();
    write(&base.join("secret.liquid"), "");
    write(&base.join("passwd"), "");
    let root = theme(
        &base,
        &[(
            "sections/a.liquid",
            "{% render '../x' %}\n{% render 'a/b' %}\n{% render 'a\\b' %}\n{{ '../../passwd' | asset_url }}\n{{ '/etc/passwd' | asset_url }}\n{% section '../sections/a' %}\n{% content_for 'block', type: '../x' %}\n",
        )],
    );
    assert_eq!(targets(&root, "sections/a.liquid"), vec![]);
}

/// Graphicle's network-path guard: a target reached through a link that
/// leaves the theme is outside it and gets nothing.
#[cfg(unix)]
#[test]
fn a_snippet_linked_from_outside_the_theme_gets_no_edge() {
    let (_d, base) = tmp();
    write(&base.join("outside/card.liquid"), "");
    let root = theme(&base, &[("sections/a.liquid", "{% render 'card' %}\n")]);
    fs::create_dir_all(root.join("snippets")).unwrap();
    std::os::unix::fs::symlink(
        base.join("outside/card.liquid"),
        root.join("snippets/card.liquid"),
    )
    .unwrap();
    assert_eq!(targets(&root, "sections/a.liquid"), vec![]);
    assert_eq!(unresolved(&root, "sections/a.liquid"), vec![]);
}

#[test]
fn edges_are_deduplicated_and_in_source_order() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("snippets/a.liquid", ""),
            ("snippets/b.liquid", ""),
            (
                "sections/s.liquid",
                "{% render 'b' %}{% render 'a' %}\n{% render 'a' %}{% render 'a' %}\n",
            ),
        ],
    );
    let t = targets(&root, "sections/s.liquid");
    assert_eq!(
        t.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
        [
            "snippets/b.liquid",
            "snippets/a.liquid",
            "snippets/a.liquid"
        ]
    );
    assert_eq!(
        t.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(),
        ["L1", "L1", "L2"]
    );
}

#[test]
fn pathological_unclosed_openers_are_linear() {
    let (_d, base) = tmp();
    let body = format!(
        "{}{}{}",
        "{% ".repeat(200_000),
        "{{ ".repeat(200_000),
        "'".repeat(200_000)
    );
    let root = theme(&base, &[("sections/a.liquid", &body)]);
    let start = Instant::now();
    extract_liquid(&root.join("sections/a.liquid"));
    assert!(start.elapsed().as_secs_f64() < 5.0 * slack());
}

#[test]
fn broken_fixture_lists_exactly_three_unresolved() {
    let (_d, base) = tmp();
    let root = fixture(&base, true);
    assert_eq!(
        unresolved(&root, "sections/main.liquid"),
        vec![
            t3("snippet", "snippets/missing-card.liquid", "L1"),
            t3("asset", "assets/missing.css", "L2"),
            t3("t", "missing.key", "L3"),
        ]
    );
    let kinds: BTreeSet<String> = edges(&root, "sections/main.liquid")
        .iter()
        .map(|e| s(&e["confidence"]))
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["AMBIGUOUS".to_string(), "EXTRACTED".to_string()])
    );
}

#[test]
fn unresolved_survives_build_and_export() {
    let (_d, base) = tmp();
    let root = fixture(&base, true);
    let graph = graph_of(&liquid_files(&root), &root);
    let refs: BTreeSet<String> = graph
        .nodes()
        .iter()
        .filter(|n| n.attributes.get("unresolved") == Some(&json!(true)))
        .map(|n| s(&n.id))
        .collect();
    assert_eq!(refs.len(), 3);
    assert!(refs.iter().all(|n| n.starts_with("ref_liquid_")));
    let mut ambiguous = 0;
    for (_, v, e) in graph.iter_edges() {
        if refs.contains(&s(&graph.nodes()[v].id)) {
            assert_ne!(e.attributes.get("confidence"), Some(&json!("EXTRACTED")));
            if e.attributes.get("confidence") == Some(&json!("AMBIGUOUS")) {
                ambiguous += 1;
            }
        }
    }
    assert_eq!(ambiguous, 3);
}

#[test]
fn other_unresolved_kinds() {
    let (_d, base) = tmp();
    let schema = json!({"blocks": [{"type": "ghost"}]}).to_string();
    let body = format!(
        "{{% section 'nope' %}}\n{{% sections 'nogroup' %}}\n{{% content_for 'block', type: 'noblock' %}}\n{{% schema %}}\n{schema}\n{{% endschema %}}\n"
    );
    let root = theme(&base, &[("sections/a.liquid", &body)]);
    let kinds: Vec<String> = unresolved(&root, "sections/a.liquid")
        .into_iter()
        .map(|k| k.0)
        .collect();
    assert_eq!(kinds, ["section", "section_group", "block", "block"]);
}

#[test]
fn no_locale_no_t_edges_and_no_unresolved_t() {
    let (_d, base) = tmp();
    let root = theme(&base, &[("sections/a.liquid", "{{ 'a.b' | t }}\n")]);
    assert_eq!(unresolved(&root, "sections/a.liquid"), vec![]);
}

fn update_graph(root: &Path) -> Value {
    let args = vec!["update".to_string(), p(root)];
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap()).unwrap()
}

fn links(graph: &Value) -> Vec<Value> {
    arr(graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .unwrap_or(&Value::Null))
}

#[test]
fn extraction_is_deterministic() {
    let (_d, base) = tmp();
    let root = fixture(&base, true);
    let files = liquid_files(&root);
    let first: Vec<Value> = files.iter().map(|f| extract_liquid(f)).collect();
    let second: Vec<Value> = files.iter().map(|f| extract_liquid(f)).collect();
    assert_eq!(first, second);
    let mut shuffled = files.clone();
    shuffled.reverse();
    let a = extract(&files, &options(&root)).unwrap();
    let b = extract(&shuffled, &options(&root)).unwrap();
    let key = |v: &Value, k: &str| {
        arr(&v[k])
            .iter()
            .map(|x| x.to_string())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(key(&a, "nodes"), key(&b, "nodes"));
    assert_eq!(key(&a, "edges"), key(&b, "edges"));
}

#[test]
fn two_updates_give_the_same_graph() {
    let (_d, base) = tmp();
    let root = fixture(&base, true);
    let g1 = update_graph(&root);
    let g2 = update_graph(&root);
    let norm = |g: &Value| {
        (
            arr(&g["nodes"])
                .iter()
                .map(|n| n.to_string())
                .collect::<BTreeSet<_>>(),
            links(g)
                .iter()
                .map(|e| e.to_string())
                .collect::<BTreeSet<_>>(),
        )
    };
    assert_eq!(norm(&g1), norm(&g2));
    let unresolved = links(&g1)
        .iter()
        .filter(|e| e["confidence"] == "AMBIGUOUS" && s(&e["target"]).starts_with("ref_liquid_"))
        .count();
    assert_eq!(unresolved, 3);
}

#[test]
fn two_megabyte_file_is_fast() {
    let (_d, base) = tmp();
    let line =
        "{% render 'x' %}{{ 'a.b' | t }}{%- liquid\n  echo 'c.d' | t\n-%}\n<div>text</div>\n";
    let body = line.repeat(2 * 1024 * 1024 / line.len());
    let root = theme(&base, &[("sections/a.liquid", &body)]);
    let start = Instant::now();
    extract_liquid(&root.join("sections/a.liquid"));
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
}

/// Debug builds run the timing checks slower than upstream's interpreter
/// runs its release; the bound stays linear.
fn slack() -> f64 {
    if cfg!(debug_assertions) { 5.0 } else { 1.0 }
}

#[test]
fn inline_asset_content_filter_links_the_asset() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/icon.svg", "<svg/>"),
            (
                "sections/a.liquid",
                "{{ 'icon.svg' | inline_asset_content }}\n{{ 'gone.svg' | inline_asset_content }}\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![t3("references", "assets/icon.svg", "L1")]
    );
    let unresolved: Vec<Value> = edges(&root, "sections/a.liquid")
        .into_iter()
        .filter(|e| e["confidence"] == "AMBIGUOUS")
        .collect();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0]["source_location"], "L2");
}

#[test]
fn content_for_blocks_with_theme_blocks_infers_public_blocks() {
    let (_d, base) = tmp();
    let schema = json!({"name": "S", "blocks": [{"type": "@theme"}, {"type": "@app"}]}).to_string();
    let named = json!({"name": "N", "blocks": [{"type": "card"}]}).to_string();
    let open =
        format!("{{% content_for 'blocks' %}}\n{{% schema %}}\n{schema}\n{{% endschema %}}\n");
    let named_body =
        format!("{{% content_for 'blocks' %}}\n{{% schema %}}\n{named}\n{{% endschema %}}\n");
    let no_call = format!("{{% schema %}}\n{schema}\n{{% endschema %}}\n");
    let root = theme(
        &base,
        &[
            ("blocks/card.liquid", ""),
            ("blocks/badge.liquid", ""),
            ("blocks/_private.liquid", ""),
            ("sections/open.liquid", &open),
            ("sections/named.liquid", &named_body),
            ("sections/no_call.liquid", &no_call),
        ],
    );
    let inferred: Vec<Value> = edges(&root, "sections/open.liquid")
        .into_iter()
        .filter(|e| e["confidence"] == "INFERRED")
        .collect();
    let mut names: Vec<String> = inferred
        .iter()
        .map(|e| {
            Path::new(&s(&e["target_file"]))
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["badge.liquid", "card.liquid"]);
    assert!(inferred.iter().all(|e| e["relation"] == "imports"));
    assert_eq!(inferred[0]["source_location"], "L1");
    for rel in ["sections/named.liquid", "sections/no_call.liquid"] {
        assert!(
            edges(&root, rel)
                .iter()
                .all(|e| e["confidence"] != "INFERRED"),
            "{rel}"
        );
    }
}

#[test]
fn asset_img_url_filter_links_the_asset() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/logo.png", ""),
            (
                "sections/a.liquid",
                "<img src=\"{{ 'logo.png' | asset_img_url: '100x' }}\">\n",
            ),
        ],
    );
    assert_eq!(
        targets(&root, "sections/a.liquid"),
        vec![t3("references", "assets/logo.png", "L1")]
    );
}

/// Python's `json.dumps(data, indent=2)`.
fn pretty(data: &Value) -> String {
    serde_json::to_string_pretty(data).unwrap()
}

#[test]
fn enabled_and_disabled_on_link_templates_and_groups() {
    let (_d, base) = tmp();
    let schema = pretty(&json!({
        "name": "Banner",
        "enabled_on": {"templates": ["index", "customers/account", "*"], "groups": ["header", "aside"]},
        "disabled_on": {"templates": ["cart", "ghost"]},
    }));
    let body = format!("{{% schema %}}\n{schema}\n{{% endschema %}}\n");
    let root = theme(
        &base,
        &[
            ("templates/index.json", "{}"),
            ("templates/customers/account.json", "{}"),
            ("templates/cart.liquid", ""),
            ("sections/header-group.json", "{}"),
            ("sections/aside.json", "{}"),
            ("sections/banner.liquid", &body),
        ],
    );
    let mut t: Vec<String> = targets(&root, "sections/banner.liquid")
        .into_iter()
        .map(|x| x.1)
        .collect();
    t.sort();
    assert_eq!(
        t,
        [
            "sections/aside.json",
            "sections/header-group.json",
            "templates/cart.liquid",
            "templates/customers/account.json",
            "templates/index.json",
        ]
    );
    let unresolved: Vec<Value> = edges(&root, "sections/banner.liquid")
        .into_iter()
        .filter(|e| e["confidence"] == "AMBIGUOUS")
        .collect();
    assert_eq!(unresolved.len(), 1);
    assert!(s(&unresolved[0]["target"]).starts_with("ref_liquid_template_"));
}

#[test]
fn preset_blocks_link_existing_block_files_nested_and_dict_form() {
    let (_d, base) = tmp();
    let schema = pretty(&json!({
        "name": "Hero",
        "blocks": [{"type": "local", "name": "Local"}],
        "presets": [
            {"name": "A", "blocks": [
                {"type": "card", "blocks": [{"type": "badge"}]},
                {"type": "local"},
                {"type": "@app"},
                {"type": "nofile"},
            ]},
            {"name": "B", "blocks": {"x": {"type": "tile", "blocks": {"y": {"type": "card"}}}}},
        ],
    }));
    let body = format!("{{% schema %}}\n{schema}\n{{% endschema %}}\n");
    let root = theme(
        &base,
        &[
            ("blocks/card.liquid", ""),
            ("blocks/badge.liquid", ""),
            ("blocks/tile.liquid", ""),
            ("sections/hero.liquid", &body),
        ],
    );
    let mut t: Vec<String> = targets(&root, "sections/hero.liquid")
        .into_iter()
        .filter(|x| x.0 == "imports")
        .map(|x| x.1)
        .collect();
    t.sort();
    assert_eq!(
        t,
        [
            "blocks/badge.liquid",
            "blocks/card.liquid",
            "blocks/tile.liquid"
        ]
    );
    assert!(
        edges(&root, "sections/hero.liquid")
            .iter()
            .all(|e| e["confidence"] != "AMBIGUOUS")
    );
}

// -- settings ---------------------------------------------------------------

const SETTINGS_SCHEMA: &str = "/* synthetic schema */\n[\n  {\"name\": \"theme_info\", \"theme_name\": \"Demo\"},\n  {\n    \"name\": \"Header\",\n    \"settings\": [\n      {\"type\": \"header\", \"content\": \"Header\"},\n      {\"type\": \"checkbox\", \"id\": \"show_breadcrumbs\", \"label\": \"Breadcrumbs\"},\n      {\"type\": \"select\", \"id\": \"text_direction\", \"label\": \"Direction\"},\n      {\"type\": \"text\", \"id\": \"logo\", \"label\": \"Logo\"}\n    ]\n  }\n]\n";

fn line_of(text: &str, needle: &str) -> usize {
    text[..text.find(needle).unwrap()].matches('\n').count() + 1
}

/// Edges leaving the file, each with its target node under `node`.
fn used(root: &Path, rel: &str) -> Vec<Value> {
    let result = run(root, rel);
    let nodes = nodes_by_id(&result);
    let fid = make_id([p(&root.join(rel))]);
    arr(&result["edges"])
        .into_iter()
        .filter(|e| s(&e["source"]) == fid && nodes.contains_key(&s(&e["target"])))
        .map(|mut e| {
            e["node"] = nodes[&s(&e["target"])].clone();
            e
        })
        .collect()
}

fn by_label(edges: &[Value], label: &str) -> Vec<Value> {
    edges
        .iter()
        .filter(|e| e["node"]["label"] == label)
        .cloned()
        .collect()
}

#[test]
fn settings_global_links_to_schema_line() {
    let (_d, base) = tmp();
    let layout = "{{ settings.show_breadcrumbs }}\n{% if settings.text_direction == 'rtl' %}x{% endif %}\n{% liquid\n  assign a = 1\n  echo settings.logo\n%}\n";
    let root = theme(
        &base,
        &[
            ("layout/password.liquid", layout),
            ("config/settings_schema.json", SETTINGS_SCHEMA),
        ],
    );
    let edges = used(&root, "layout/password.liquid");
    for (sid, line) in [("show_breadcrumbs", 1), ("text_direction", 2), ("logo", 5)] {
        let found = by_label(&edges, &format!("settings.{sid}"));
        assert_eq!(found.len(), 1, "{sid}");
        let e = &found[0];
        assert_eq!(
            (s(&e["relation"]), s(&e["confidence"])),
            ("references".into(), "EXTRACTED".into())
        );
        assert_eq!(s(&e["source_location"]), format!("L{line}"));
        assert_eq!(
            PathBuf::from(s(&e["node"]["source_file"])),
            root.join("config/settings_schema.json")
        );
        let needle = format!("\"id\": \"{sid}\"");
        assert_eq!(
            s(&e["node"]["source_location"]),
            format!("L{}", line_of(SETTINGS_SCHEMA, &needle))
        );
    }
}

#[test]
fn settings_bracket_form_links() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "layout/password.liquid",
                "{{ settings['logo'] }}{{ settings[\"logo\"] }}{{ settings[var] }}\n",
            ),
            ("config/settings_schema.json", SETTINGS_SCHEMA),
        ],
    );
    let edges = used(&root, "layout/password.liquid");
    assert_eq!(by_label(&edges, "settings.logo").len(), 1);
    assert_eq!(edges.len(), 1);
}

#[test]
fn settings_missing_id_is_ambiguous_unresolved() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("layout/password.liquid", "{{ settings.missing }}\n"),
            ("config/settings_schema.json", SETTINGS_SCHEMA),
        ],
    );
    let edges = used(&root, "layout/password.liquid");
    assert_eq!(edges.len(), 1);
    let e = &edges[0];
    assert_eq!(e["confidence"], "AMBIGUOUS");
    assert_eq!(e["node"]["unresolved"], true);
    assert_eq!(e["node"]["ref_kind"], "setting");
    assert_eq!(e["node"]["label"], "settings.missing");
}

#[test]
fn settings_in_nested_comment_and_t_prefix_ignored() {
    let (_d, base) = tmp();
    let layout = "{% comment %}{% comment %}{{ settings.logo }}{% endcomment %}{{ settings.logo }}{% endcomment %}\n{{ product.settings.logo }}{{ 't:settings.logo' }}\n";
    let root = theme(
        &base,
        &[
            ("layout/password.liquid", layout),
            ("config/settings_schema.json", SETTINGS_SCHEMA),
        ],
    );
    assert_eq!(used(&root, "layout/password.liquid"), Vec::<Value>::new());
}

/// Upstream lowers its size limit to 10 bytes for the second case; this
/// port writes a schema past the real 8 MiB limit instead.
#[test]
fn settings_hostile_schema_is_treated_as_missing() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("layout/password.liquid", "{{ settings.logo }}\n"),
            ("config/settings_schema.json", "[{"),
        ],
    );
    let confidences = |root: &Path| {
        used(root, "layout/password.liquid")
            .iter()
            .map(|e| s(&e["confidence"]))
            .collect::<Vec<_>>()
    };
    assert_eq!(confidences(&root), ["AMBIGUOUS"]);
    let big = format!("{}{}", SETTINGS_SCHEMA, " ".repeat(8 * 1024 * 1024));
    let root = theme(
        &base.join("big"),
        &[
            ("layout/password.liquid", "{{ settings.logo }}\n"),
            ("config/settings_schema.json", &big),
        ],
    );
    assert_eq!(confidences(&root), ["AMBIGUOUS"]);
}

#[test]
fn settings_regex_is_linear_on_a_huge_line() {
    let (_d, base) = tmp();
    let body = format!(
        "{{{{ {}x{} }}}}\n",
        "settings.".repeat(60000),
        " section.settings[ ".repeat(20000)
    );
    let root = theme(
        &base,
        &[
            ("layout/password.liquid", &body),
            ("config/settings_schema.json", SETTINGS_SCHEMA),
        ],
    );
    let start = Instant::now();
    extract_liquid(&root.join("layout/password.liquid"));
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
}

fn schema_text(data: Value) -> String {
    format!("{{% schema %}}\n{}\n{{% endschema %}}\n", pretty(&data))
}

fn setting_edges(root: &Path, rel: &str) -> Vec<Value> {
    used(root, rel)
        .into_iter()
        .filter(|e| s(&e["node"]["label"]).contains(".settings."))
        .collect()
}

#[test]
fn settings_section_links_to_schema_declared_after_the_use() {
    let (_d, base) = tmp();
    let schema = schema_text(
        json!({"name": "S", "settings": [{"type": "text", "id": "title", "label": "T"}]}),
    );
    let src = format!(
        "<h1>{{{{ section.settings.title }}}}</h1>\n{{{{ section.settings['title'] }}}}\n{schema}"
    );
    let root = theme(&base, &[("sections/s.liquid", &src)]);
    let edges = setting_edges(&root, "sections/s.liquid");
    let rows: Vec<(String, String, String)> = edges
        .iter()
        .map(|e| {
            (
                s(&e["node"]["label"]),
                s(&e["confidence"]),
                s(&e["source_location"]),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            t3("section.settings.title", "EXTRACTED", "L1"),
            t3("section.settings.title", "EXTRACTED", "L2"),
        ]
    );
    let node = &edges[0]["node"];
    assert_eq!(
        PathBuf::from(s(&node["source_file"])),
        root.join("sections/s.liquid")
    );
    assert_eq!(
        s(&node["source_location"]),
        format!("L{}", line_of(&src, "\"id\": \"title\""))
    );
}

#[test]
fn settings_block_file_links_to_its_own_schema() {
    let (_d, base) = tmp();
    let src = format!(
        "{{{{ block.settings.width }}}}\n{}",
        schema_text(json!({"name": "B", "settings": [{"type": "range", "id": "width"}]}))
    );
    let root = theme(&base, &[("blocks/b.liquid", &src)]);
    let edges = setting_edges(&root, "blocks/b.liquid");
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (s(&edges[0]["node"]["label"]), s(&edges[0]["confidence"])),
        ("block.settings.width".into(), "EXTRACTED".into())
    );
    assert_eq!(
        PathBuf::from(s(&edges[0]["node"]["source_file"])),
        root.join("blocks/b.liquid")
    );
}

#[test]
fn settings_block_in_section_extracted_when_one_block_defines_it() {
    let (_d, base) = tmp();
    let schema = schema_text(json!({"name": "S", "blocks": [
        {"type": "a", "name": "A", "settings": [{"type": "text", "id": "icon"}]},
        {"type": "b", "name": "B", "settings": [{"type": "text", "id": "other"}]},
    ]}));
    let root = theme(
        &base,
        &[(
            "sections/s.liquid",
            &format!("{{{{ block.settings.icon }}}}\n{schema}"),
        )],
    );
    let edges = setting_edges(&root, "sections/s.liquid");
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (s(&edges[0]["node"]["label"]), s(&edges[0]["confidence"])),
        ("block.settings.icon".into(), "EXTRACTED".into())
    );
}

#[test]
fn settings_block_in_section_inferred_when_several_blocks_define_it() {
    let (_d, base) = tmp();
    let schema = schema_text(json!({"name": "S", "blocks": [
        {"type": "a", "name": "A", "settings": [{"type": "text", "id": "icon"}]},
        {"type": "b", "name": "B", "settings": [{"type": "text", "id": "icon"}]},
    ]}));
    let root = theme(
        &base,
        &[(
            "sections/s.liquid",
            &format!("{{{{ block.settings.icon }}}}\n{schema}"),
        )],
    );
    let edges = setting_edges(&root, "sections/s.liquid");
    assert_eq!(
        edges
            .iter()
            .map(|e| (s(&e["confidence"]), e["confidence_score"].as_f64().unwrap()))
            .collect::<Vec<_>>(),
        vec![("INFERRED".to_string(), 0.55); 2]
    );
    assert_eq!(
        edges
            .iter()
            .map(|e| s(&e["target"]))
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
}

#[test]
fn settings_section_in_block_follows_the_static_parent_section() {
    let (_d, base) = tmp();
    let one = schema_text(json!({"name": "S", "settings": [{"type": "text", "id": "a"}]}));
    let one_body = format!("{{% content_for 'block', type: 'b', id: 'x' %}}\n{one}");
    let root = theme(
        &base,
        &[
            ("blocks/b.liquid", "{{ section.settings.a }}\n"),
            ("sections/one.liquid", &one_body),
        ],
    );
    let edges = setting_edges(&root, "blocks/b.liquid");
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (s(&edges[0]["node"]["label"]), s(&edges[0]["confidence"])),
        ("section.settings.a".into(), "EXTRACTED".into())
    );
    assert_eq!(
        PathBuf::from(s(&edges[0]["node"]["source_file"])),
        root.join("sections/one.liquid")
    );

    let two = schema_text(
        json!({"name": "T", "settings": [{"type": "text", "id": "a"}], "blocks": [{"type": "b"}]}),
    );
    let root = theme(
        &base.join("two"),
        &[
            ("blocks/b.liquid", "{{ section.settings.a }}\n"),
            ("sections/one.liquid", &one_body),
            ("sections/two.liquid", &two),
        ],
    );
    let edges = setting_edges(&root, "blocks/b.liquid");
    assert_eq!(
        edges
            .iter()
            .map(|e| s(&e["confidence"]))
            .collect::<Vec<_>>(),
        ["INFERRED", "INFERRED"]
    );
    let mut names: Vec<String> = edges
        .iter()
        .map(|e| {
            Path::new(&s(&e["node"]["source_file"]))
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["one.liquid", "two.liquid"]);
}

#[test]
fn settings_section_in_block_without_a_parent_is_ambiguous() {
    let (_d, base) = tmp();
    let root = theme(&base, &[("blocks/b.liquid", "{{ section.settings.a }}\n")]);
    let edges = setting_edges(&root, "blocks/b.liquid");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["confidence"], "AMBIGUOUS");
    assert_eq!(
        (
            s(&edges[0]["node"]["ref_kind"]),
            s(&edges[0]["node"]["label"])
        ),
        ("setting".into(), "section.settings.a".into())
    );
}

#[test]
fn settings_in_snippet_follow_the_sections_that_render_it() {
    let (_d, base) = tmp();
    let schema = schema_text(json!({
        "name": "S", "settings": [{"type": "text", "id": "a"}],
        "blocks": [{"type": "k", "name": "K", "settings": [{"type": "text", "id": "b"}]}],
    }));
    let section = format!("{{% render 'outer' %}}\n{schema}");
    let root = theme(
        &base,
        &[
            ("snippets/outer.liquid", "{% render 'inner' %}\n"),
            (
                "snippets/inner.liquid",
                "{{ section.settings.a }}{{ block.settings.b }}{{ block.settings.none }}\n",
            ),
            ("sections/s.liquid", &section),
        ],
    );
    let edges = setting_edges(&root, "snippets/inner.liquid");
    let resolved: Vec<&Value> = edges
        .iter()
        .filter(|e| e["confidence"] == "INFERRED")
        .collect();
    let mut labels: Vec<String> = resolved.iter().map(|e| s(&e["node"]["label"])).collect();
    labels.sort();
    assert_eq!(labels, ["block.settings.b", "section.settings.a"]);
    let files: BTreeSet<String> = resolved
        .iter()
        .map(|e| {
            Path::new(&s(&e["node"]["source_file"]))
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(files, BTreeSet::from(["s.liquid".to_string()]));
    let ambiguous: Vec<String> = edges
        .iter()
        .filter(|e| e["confidence"] == "AMBIGUOUS")
        .map(|e| s(&e["node"]["label"]))
        .collect();
    assert_eq!(ambiguous, ["block.settings.none"]);
}

// -- metafields -------------------------------------------------------------

const METAFIELDS: &str = "{\n  \"product\": [\n    {\"key\": \"video_plp\", \"namespace\": \"custom\", \"name\": \"Video PLP\", \"description\": \"\",\n     \"type\": {\"name\": \"boolean\", \"category\": \"TRUE_FALSE\"}},\n    {\"key\": \"shared\", \"namespace\": \"custom\", \"name\": \"Shared on product\", \"type\": {\"name\": \"json\", \"category\": \"JSON\"}}\n  ],\n  \"variant\": [\n    {\"key\": \"shared\", \"namespace\": \"custom\", \"name\": \"Shared on variant\", \"type\": {\"name\": \"json\", \"category\": \"JSON\"}}\n  ],\n  \"shop\": [\n    {\"key\": \"only_shop\", \"namespace\": \"ns\", \"name\": \"Only shop\", \"type\": {\"name\": \"single_line_text_field\"}}\n  ],\n  \"page\": []\n}\n";

fn metafield_theme(base: &Path, liquid: &str, metafields: Option<&str>) -> PathBuf {
    let mut files = vec![("snippets/m.liquid", liquid)];
    if let Some(m) = metafields {
        files.push((".shopify/metafields.json", m));
    }
    theme(base, &files)
}

type MetafieldGraph = (Vec<Value>, BTreeMap<String, Value>, Vec<Value>);

/// (Liquid -> use edges, nodes by id, every edge) of `snippets/m.liquid`.
fn metafield_graph(root: &Path) -> MetafieldGraph {
    let result = run(root, "snippets/m.liquid");
    let fid = make_id([p(&root.join("snippets/m.liquid"))]);
    let all = arr(&result["edges"]);
    let uses = all
        .iter()
        .filter(|e| s(&e["source"]) == fid)
        .cloned()
        .collect();
    (uses, nodes_by_id(&result), all)
}

#[test]
fn metafield_use_links_to_its_definition() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{{ product.metafields.custom.video_plp.value }}\n",
        Some(METAFIELDS),
    );
    let (uses, nodes, edges) = metafield_graph(&root);
    assert_eq!(uses.len(), 1);
    let node = &nodes[&s(&uses[0]["target"])];
    assert_eq!(
        (
            s(&node["label"]),
            s(&uses[0]["relation"]),
            s(&uses[0]["confidence"]),
            s(&uses[0]["source_location"])
        ),
        (
            "metafields.custom.video_plp".into(),
            "references".into(),
            "EXTRACTED".into(),
            "L1".into()
        )
    );
    let links: Vec<&Value> = edges.iter().filter(|e| e["source"] == node["id"]).collect();
    assert_eq!(links.len(), 1);
    let definition = &nodes[&s(&links[0]["target"])];
    assert_eq!(
        (s(&links[0]["relation"]), s(&links[0]["confidence"])),
        ("references".into(), "EXTRACTED".into())
    );
    assert_eq!(definition["label"], "metafields.custom.video_plp@product");
    assert_eq!(
        (
            s(&definition["owner"]),
            s(&definition["metafield_type"]),
            s(&definition["name"])
        ),
        ("product".into(), "boolean".into(), "Video PLP".into())
    );
    assert_eq!(
        PathBuf::from(s(&definition["source_file"])),
        root.join(".shopify/metafields.json")
    );
    assert_eq!(
        s(&definition["source_location"]),
        format!("L{}", line_of(METAFIELDS, "\"key\": \"video_plp\""))
    );
}

#[test]
fn metafield_unknown_owner_variable_is_inferred_from_a_single_definition() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{{ thing.metafields.ns.only_shop }}\n",
        Some(METAFIELDS),
    );
    let (uses, nodes, edges) = metafield_graph(&root);
    let links: Vec<&Value> = edges
        .iter()
        .filter(|e| e["source"] == uses[0]["target"])
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(
        (
            s(&links[0]["confidence"]),
            links[0]["confidence_score"].as_f64().unwrap()
        ),
        ("INFERRED".into(), 0.55)
    );
    assert_eq!(nodes[&s(&links[0]["target"])]["owner"], "shop");
}

#[test]
fn metafield_owner_variable_picks_its_own_definition_among_several() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{{ variant.metafields.custom.shared }}{{ item.metafields.custom.shared }}\n",
        Some(METAFIELDS),
    );
    let (uses, nodes, edges) = metafield_graph(&root);
    let use_id = &uses[0]["target"];
    let by_owner: BTreeMap<String, String> = edges
        .iter()
        .filter(|e| &e["source"] == use_id)
        .map(|e| (s(&nodes[&s(&e["target"])]["owner"]), s(&e["confidence"])))
        .collect();
    assert_eq!(
        by_owner,
        BTreeMap::from([
            ("variant".to_string(), "EXTRACTED".to_string()),
            ("product".to_string(), "INFERRED".to_string())
        ])
    );
}

#[test]
fn metafield_bracket_form_shares_the_use_node() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{{ product.metafields.custom.video_plp }}{{ product.metafields['custom']['video_plp'] }}\n",
        Some(METAFIELDS),
    );
    let (uses, nodes, _) = metafield_graph(&root);
    assert_eq!(
        uses.iter()
            .map(|e| s(&e["target"]))
            .collect::<BTreeSet<_>>()
            .len(),
        1
    );
    assert_eq!(
        nodes[&s(&uses[0]["target"])]["label"],
        "metafields.custom.video_plp"
    );
}

#[test]
fn metafield_multiline_tag_gets_the_line_of_the_use() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{% render 'x',\n  a: 1,\n  b: product.metafields.custom.video_plp %}\n",
        Some(METAFIELDS),
    );
    let (uses, _, _) = metafield_graph(&root);
    let lines: Vec<String> = uses
        .iter()
        .filter(|e| e["confidence"] == "EXTRACTED")
        .map(|e| s(&e["source_location"]))
        .collect();
    assert_eq!(lines, ["L3"]);
}

#[test]
fn metafield_without_definition_warns_instead_of_raising() {
    let (_d, base) = tmp();
    let root = metafield_theme(
        &base,
        "{{ product.metafields.nope.missing }}\n",
        Some(METAFIELDS),
    );
    let (uses, nodes, _) = metafield_graph(&root);
    assert_eq!(uses.len(), 1);
    let node = &nodes[&s(&uses[0]["target"])];
    assert_eq!(uses[0]["confidence"], "AMBIGUOUS");
    assert_eq!(
        (
            s(&node["label"]),
            s(&node["ref_kind"]),
            node["unresolved"].clone()
        ),
        (
            "metafields.nope.missing".into(),
            "metafield".into(),
            json!(true)
        )
    );
    assert_eq!(node["warning"], "not defined in .shopify/metafields.json");
}

/// Upstream's third case lowers the size limit to 10 bytes for a 64-byte
/// file that does not parse either; the file here is just unparsable.
#[test]
fn metafield_without_definitions_file_or_with_a_hostile_one_warns() {
    let (_d, base) = tmp();
    for (i, content) in [None, Some("{["), Some(&*"x".repeat(64))]
        .into_iter()
        .enumerate()
    {
        let sub = base.join(format!("t{i}"));
        let root = metafield_theme(&sub, "{{ product.metafields.custom.video_plp }}\n", content);
        let (uses, nodes, _) = metafield_graph(&root);
        assert_eq!(
            nodes[&s(&uses[0]["target"])]["warning"],
            "no .shopify/metafields.json"
        );
    }
}

#[test]
fn metafield_regex_is_linear_on_a_huge_line() {
    let (_d, base) = tmp();
    let body = format!(
        "{{{{ {}{}{} }}}}\n",
        "a.metafields x ".repeat(40000),
        " metafields[ ".repeat(20000),
        "a".repeat(500000)
    );
    let root = metafield_theme(&base, &body, Some(METAFIELDS));
    let start = Instant::now();
    extract_liquid(&root.join("snippets/m.liquid"));
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
}

#[test]
fn settings_in_snippets_and_unknown_ids_are_ambiguous() {
    let (_d, base) = tmp();
    let section = format!(
        "{{{{ section.settings.nope }}}}{{{{ block.settings[var] }}}}\n{}",
        schema_text(json!({"name": "S", "settings": []}))
    );
    let root = theme(
        &base,
        &[
            (
                "snippets/x.liquid",
                "{{ block.settings.a }}{{ section.settings.a }}\n",
            ),
            ("sections/s.liquid", &section),
        ],
    );
    let snippet: Vec<(String, String)> = setting_edges(&root, "snippets/x.liquid")
        .iter()
        .map(|e| (s(&e["confidence"]), s(&e["node"]["ref_kind"])))
        .collect();
    assert_eq!(
        snippet,
        vec![("AMBIGUOUS".to_string(), "setting".to_string()); 2]
    );
    let missing = setting_edges(&root, "sections/s.liquid");
    assert_eq!(missing.len(), 1);
    assert_eq!(
        (
            s(&missing[0]["confidence"]),
            s(&missing[0]["node"]["label"])
        ),
        ("AMBIGUOUS".into(), "section.settings.nope".into())
    );
}

// -- CSS in Liquid ----------------------------------------------------------

fn css_nodes(root: &Path, rel: &str) -> BTreeMap<String, String> {
    arr(&run(root, rel)["nodes"])
        .into_iter()
        .filter(|n| s(&n["label"]).starts_with(['.', '#']))
        .map(|n| (s(&n["label"]), s(&n["source_location"])))
        .collect()
}

#[test]
fn css_liquid_selectors_keep_source_lines() {
    let (_d, base) = tmp();
    let body = "{{ settings.c }}\n.first { color: {{ settings.c }}; }\n{% comment %}\n  .masked {}\n  {% comment %} .inner {} {% endcomment %}\n  .hidden {}\n{% endcomment %}\n{% if x %}\n.after { margin: 0 }\n{% endif %}\n";
    let root = theme(&base, &[("assets/x.css.liquid", body)]);
    assert_eq!(
        css_nodes(&root, "assets/x.css.liquid"),
        BTreeMap::from([
            (".first".to_string(), "L2".to_string()),
            (".after".to_string(), "L9".to_string())
        ])
    );
}

#[test]
fn css_liquid_keeps_raw_content_and_blanks_tags() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "assets/y.css.liquid",
            "{% raw %}.lit {}{% endraw %}\n.real{% if a %}-x{% endif %} {}\n",
        )],
    );
    let nodes = css_nodes(&root, "assets/y.css.liquid");
    assert!(
        nodes.contains_key(".lit") && nodes.contains_key(".real"),
        "{nodes:?}"
    );
}

#[test]
fn css_liquid_strip_preserves_line_structure() {
    let src = "a{% comment %}\nb{% comment %}\nc{% endcomment %}\nd{% endcomment %}\ne {{ x\n}} f\n{% if %}";
    let out = strip_liquid(src, "", false);
    assert_eq!(out.matches('\n').count(), src.matches('\n').count());
    assert_eq!(out.chars().count(), src.chars().count());
    assert!(!out.contains('b') && !out.contains('c') && !out.contains('d'));
    assert!(out.starts_with('a') && out.contains('e') && out.contains('f'));
}

/// Upstream runs this in a fresh interpreter to catch an import cycle; the
/// port has none to catch, so the extraction itself is checked.
#[test]
fn js_liquid_symbols_in_a_fresh_extraction() {
    let (_d, base) = tmp();
    let root = theme(&base, &[("assets/a.js.liquid", "function f() {}\n")]);
    let result = run(&root, "assets/a.js.liquid");
    assert!(
        arr(&result["nodes"]).iter().any(|n| n["label"] == "f()"),
        "{result}"
    );
}

const APP_JS: &str = "(function () {\nvar u = {{ 'x.js' | asset_url | json }};\n{% if a %}\n\nclass CartDrawer extends HTMLElement {}\n{% endif %}\n{% comment %}\nfunction ghost() {}\n{% endcomment %}\nfunction openCart() {}\n})();\n";

fn js_nodes(root: &Path, rel: &str) -> BTreeMap<String, (String, String)> {
    arr(&run(root, rel)["nodes"])
        .into_iter()
        .filter(|n| n["source_location"].is_string())
        .map(|n| {
            (
                s(&n["label"]),
                (s(&n["source_location"]), s(&n["source_file"])),
            )
        })
        .collect()
}

#[test]
fn js_liquid_symbols_keep_source_lines_and_file() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[("assets/app.js.liquid", APP_JS), ("assets/x.js", "// x\n")],
    );
    let nodes = js_nodes(&root, "assets/app.js.liquid");
    let path = p(&root.join("assets/app.js.liquid"));
    assert_eq!(nodes["CartDrawer"], ("L5".to_string(), path.clone()));
    assert_eq!(nodes["openCart()"], ("L10".to_string(), path));
    assert!(!nodes.keys().any(|l| l.contains("ghost")));
}

/// bdac4327 (#5579): `target_file` is compared by path components, so a
/// native Windows spelling matches too.
fn target_matches_relative(target_file: &str, rel: &str) -> bool {
    let parts: Vec<&str> = target_file
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    let rel_parts: Vec<&str> = rel.split('/').collect();
    !rel_parts.is_empty()
        && parts.len() >= rel_parts.len()
        && parts[parts.len() - rel_parts.len()..] == rel_parts[..]
}

#[test]
fn js_liquid_keeps_liquid_references() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[("assets/app.js.liquid", APP_JS), ("assets/x.js", "// x\n")],
    );
    let result = run(&root, "assets/app.js.liquid");
    assert!(
        arr(&result["edges"])
            .iter()
            .any(|e| e["relation"] == "references"
                && target_matches_relative(&s(&e["target_file"]), "assets/x.js"))
    );
}

#[test]
fn js_liquid_keeps_liquid_references_handles_windows_separators() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[("assets/app.js.liquid", APP_JS), ("assets/x.js", "// x\n")],
    );
    let result = run(&root, "assets/app.js.liquid");
    let windows: Vec<String> = arr(&result["edges"])
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| format!("C:{}", s(&e["target_file"]).replace('/', "\\")))
        .collect();
    assert!(
        windows
            .iter()
            .any(|t| t.contains('\\') && target_matches_relative(t, "assets/x.js"))
    );
    assert!(!target_matches_relative(
        r"C:\tmp\theme\not_assets\x.js",
        "assets/x.js"
    ));
}

/// Upstream patches `tempfile` to prove the JS pass reads from memory; the
/// port's pass takes the bytes directly, so the result is checked.
#[test]
fn js_liquid_uses_no_temporary_file() {
    let (_d, base) = tmp();
    let root = theme(&base, &[("assets/app.js.liquid", APP_JS)]);
    assert!(js_nodes(&root, "assets/app.js.liquid").contains_key("CartDrawer"));
    let names: Vec<String> = fs::read_dir(root.join("assets"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["app.js.liquid"]);
}

#[test]
fn stylesheet_selectors_carry_the_absolute_line_of_the_liquid_file() {
    let (_d, base) = tmp();
    let body = "<div class=\"sec-x\">{{ section.settings.a }}</div>\n\n{% stylesheet %}\n.sec-x { color: red; }\n\n@media (min-width: 750px) { .sec-y:hover { color: blue } }\n{% endstylesheet %}\n.not-css {}\n";
    let root = theme(&base, &[("sections/s.liquid", body)]);
    assert_eq!(
        css_nodes(&root, "sections/s.liquid"),
        BTreeMap::from([
            (".sec-x".to_string(), "L4".to_string()),
            (".sec-y".to_string(), "L6".to_string())
        ])
    );
}

// -- custom elements --------------------------------------------------------

const EL_JS: &str = "// el\n\ncustomElements.define('x-popover', class extends HTMLElement {});\n";

/// (edge, target node) for the `<x-y>` edges leaving `rel`.
fn ce_edges(root: &Path, rel: &str) -> Vec<(Value, Value)> {
    let result = run(root, rel);
    let nodes = nodes_by_id(&result);
    let fid = make_id([p(&root.join(rel))]);
    arr(&result["edges"])
        .into_iter()
        .filter(|e| s(&e["source"]) == fid)
        .filter_map(|e| {
            let node = nodes.get(&s(&e["target"]))?.clone();
            s(&node["label"]).starts_with('<').then_some((e, node))
        })
        .collect()
}

#[test]
fn custom_element_tag_links_to_its_define() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/el.js", EL_JS),
            (
                "snippets/pop.liquid",
                "<div>\n{% if a %}\n{% endif %}\n<x-popover open>hi</x-popover>\n",
            ),
        ],
    );
    let found = ce_edges(&root, "snippets/pop.liquid");
    assert_eq!(found.len(), 1);
    let (edge, node) = &found[0];
    assert_eq!(
        (
            s(&edge["relation"]),
            s(&edge["confidence"]),
            s(&edge["source_location"])
        ),
        ("references".into(), "EXTRACTED".into(), "L4".into())
    );
    assert_eq!(node["label"], "<x-popover>");
    assert_eq!(s(&node["source_file"]), p(&root.join("assets/el.js")));
    assert_eq!(node["source_location"], "L3");
}

#[test]
fn custom_element_define_inside_js_comments_is_not_a_definition() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "assets/el.js",
                "// customElements.define('x-line', class {});\n/* customElements.define('x-block', class {});\n   customElements.define('x-block2', class {}); */\nconst u = \"https://example.com/a\"; customElements.define('x-real', class {});\n",
            ),
            (
                "sections/s.liquid",
                "{% javascript %}\n// customElements.define('x-js', class {});\n{% endjavascript %}\n<x-line></x-line><x-block></x-block><x-block2></x-block2><x-js></x-js><x-real></x-real>\n",
            ),
        ],
    );
    let resolved: BTreeMap<String, String> = ce_edges(&root, "sections/s.liquid")
        .into_iter()
        .filter(|(_, n)| s(&n["source_file"]).ends_with("el.js"))
        .map(|(_, n)| (s(&n["label"]), s(&n["source_location"])))
        .collect();
    assert_eq!(
        resolved,
        BTreeMap::from([("<x-real>".to_string(), "L4".to_string())])
    );
}

#[test]
fn custom_element_in_comment_schema_and_closing_tag_makes_nothing() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/el.js", EL_JS),
            (
                "snippets/pop.liquid",
                "{% comment %}\n<x-popover>\n{% comment %}<x-popover>{% endcomment %}\n<x-popover>\n{% endcomment %}\n</x-popover>\n{% schema %}{\"name\": \"<x-popover>\"}{% endschema %}\n",
            ),
        ],
    );
    assert!(ce_edges(&root, "snippets/pop.liquid").is_empty());
}

#[test]
fn custom_element_affected_from_the_js_lists_the_liquid() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/el.js", EL_JS),
            ("snippets/pop.liquid", "<x-popover></x-popover>\n"),
        ],
    );
    let mut files = liquid_files(&root);
    files.push(root.join("assets/el.js"));
    files.sort();
    let graph = graph_of(&files, &root);
    let seed = node_id_where(&graph, |label, _| label == "el.js");
    let sources = affected_sources(&graph, &seed);
    assert!(
        sources.iter().any(|s| s.ends_with("snippets/pop.liquid")),
        "{sources:?}"
    );
}

#[test]
fn custom_element_is_attribute_with_either_quote() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "assets/el.js",
                "customElements.define('cart-button', class {}, { extends: 'button' });\n",
            ),
            (
                "snippets/a.liquid",
                "<button is=\"cart-button\"></button>\n<button is='cart-button'></button>\n",
            ),
        ],
    );
    let rows: Vec<(String, String)> = ce_edges(&root, "snippets/a.liquid")
        .iter()
        .map(|(e, n)| (s(&e["source_location"]), s(&n["label"])))
        .collect();
    assert_eq!(
        rows,
        pairs(&[("L1", "<cart-button>"), ("L2", "<cart-button>")])
    );
}

#[test]
fn custom_element_reserved_html_names_are_not_elements() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "snippets/a.liquid",
            "<font-face></font-face><missing-glyph/><annotation-xml>\n",
        )],
    );
    assert!(ce_edges(&root, "snippets/a.liquid").is_empty());
    assert_eq!(unresolved(&root, "snippets/a.liquid"), vec![]);
}

#[test]
fn custom_element_without_a_define_is_unresolved() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "snippets/a.liquid",
            "<p></p>\n<judgeme-widget data-id=\"1\"></judgeme-widget>\n",
        )],
    );
    let found = ce_edges(&root, "snippets/a.liquid");
    assert_eq!(found.len(), 1);
    let (edge, node) = &found[0];
    assert_eq!(
        (s(&edge["confidence"]), s(&edge["source_location"])),
        ("AMBIGUOUS".into(), "L2".into())
    );
    assert_eq!(node["label"], "<judgeme-widget>");
    assert_eq!(node["unresolved"], true);
    assert_eq!(node["ref_kind"], "custom_element");
}

#[test]
fn custom_element_defined_in_a_javascript_block_resolves_from_another_file() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "sections/s.liquid",
                "{% javascript %}\n\ncustomElements.define('x-slider', class extends HTMLElement {});\n{% endjavascript %}\n",
            ),
            ("snippets/a.liquid", "<x-slider></x-slider>\n"),
        ],
    );
    let found = ce_edges(&root, "snippets/a.liquid");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0["confidence"], "EXTRACTED");
    assert_eq!(
        s(&found[0].1["source_file"]),
        p(&root.join("sections/s.liquid"))
    );
    assert_eq!(found[0].1["source_location"], "L3");
}

#[test]
fn custom_element_inside_liquid_tag_string_literals_counts() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/el.js", EL_JS),
            (
                "snippets/a.liquid",
                "{% liquid\n  if a\n    echo '<x-popover open>'\n  endif\n%}\n{{ '<x-popover>' }}\n",
            ),
        ],
    );
    let lines: Vec<String> = ce_edges(&root, "snippets/a.liquid")
        .iter()
        .map(|(e, _)| s(&e["source_location"]))
        .collect();
    assert_eq!(lines, ["L3", "L6"]);
}

// -- CSS classes ------------------------------------------------------------

/// (selector label, selector file, line, score) of the INFERRED class edges
/// leaving `rel`.
fn class_edges(root: &Path, rel: &str) -> Vec<(String, String, String, f64)> {
    let result = run(root, rel);
    let nodes = nodes_by_id(&result);
    let fid = make_id([p(&root.join(rel))]);
    let mut out = vec![];
    for e in arr(&result["edges"]) {
        let Some(node) = nodes.get(&s(&e["target"])) else {
            continue;
        };
        if s(&e["source"]) == fid
            && e["confidence"] == "INFERRED"
            && s(&node["label"]).starts_with('.')
        {
            assert_eq!(e["relation"], "references");
            let file = Path::new(&s(&node["source_file"]))
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((
                s(&node["label"]),
                file,
                s(&e["source_location"]),
                e["confidence_score"].as_f64().unwrap(),
            ));
        }
    }
    out.sort_by(|a, b| (&a.2, &a.0, &a.1).cmp(&(&b.2, &b.0, &b.1)));
    out
}

fn c4(a: &str, b: &str, c: &str) -> (String, String, String, f64) {
    (a.into(), b.into(), c.into(), 0.55)
}

#[test]
fn css_class_tokens_link_to_selectors_in_css_and_css_liquid() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/base.css", ".btn { color: red }\n"),
            (
                "assets/c.css.liquid",
                ".is-open { color: {{ settings.c }} }\n",
            ),
            (
                "snippets/a.liquid",
                "<a class=\"btn btn--{{ x }} {% if y %}is-open{% endif %}\">\n",
            ),
        ],
    );
    assert_eq!(
        class_edges(&root, "snippets/a.liquid"),
        vec![
            c4(".btn", "assets/base.css", "L1"),
            c4(".is-open", "assets/c.css.liquid", "L1")
        ]
    );
}

#[test]
fn css_class_with_escaped_characters_links_by_its_unescaped_name() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "assets/u.css",
                ".md\\:flex { display: flex }\n.w-1\\/2 { width: 50% }\n",
            ),
            ("snippets/a.liquid", "<div class=\"md:flex w-1/2\"></div>\n"),
        ],
    );
    assert_eq!(
        class_edges(&root, "snippets/a.liquid"),
        vec![
            c4(".md:flex", "assets/u.css", "L1"),
            c4(".w-1/2", "assets/u.css", "L1")
        ]
    );
}

fn set_old_mtime(path: &Path) {
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
}

#[test]
fn class_index_recomputes_when_a_file_is_swapped_or_keeps_an_old_mtime() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/a.css", ".one {}\n"),
            ("snippets/s.liquid", "<i class=\"one two\"></i>\n"),
        ],
    );
    set_old_mtime(&root.join("assets/a.css"));
    let labels = |root: &Path| {
        class_edges(root, "snippets/s.liquid")
            .into_iter()
            .map(|c| c.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&root), [".one"]);
    // Same (old) mtime, different content and size.
    fs::write(root.join("assets/a.css"), ".two  {}\n").unwrap();
    set_old_mtime(&root.join("assets/a.css"));
    assert_eq!(labels(&root), [".two"]);
    // Delete one file and add another: the file count is unchanged.
    fs::remove_file(root.join("assets/a.css")).unwrap();
    fs::write(root.join("assets/b.css"), ".one {}\n").unwrap();
    set_old_mtime(&root.join("assets/b.css"));
    let rows: Vec<(String, String)> = class_edges(&root, "snippets/s.liquid")
        .into_iter()
        .map(|c| (c.0, c.1))
        .collect();
    assert_eq!(rows, pairs(&[(".one", "assets/b.css")]));
}

#[test]
fn custom_element_index_recomputes_when_a_file_is_swapped() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/a.js", "customElements.define('x-aa', class {});\n"),
            ("snippets/s.liquid", "<x-aa></x-aa><x-bb></x-bb>\n"),
        ],
    );
    set_old_mtime(&root.join("assets/a.js"));
    let labels = |root: &Path| {
        ce_edges(root, "snippets/s.liquid")
            .into_iter()
            .filter(|(_, n)| s(&n["source_file"]).ends_with(".js"))
            .map(|(_, n)| s(&n["label"]))
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&root), ["<x-aa>"]);
    fs::remove_file(root.join("assets/a.js")).unwrap();
    fs::write(
        root.join("assets/b.js"),
        "customElements.define('x-bb', class {});\n",
    )
    .unwrap();
    set_old_mtime(&root.join("assets/b.js"));
    assert_eq!(labels(&root), ["<x-bb>"]);
}

#[test]
fn css_class_defined_in_two_files_links_to_both() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/a.css", ".card {}\n"),
            ("assets/b.css", "\n.card {}\n"),
            ("snippets/a.liquid", "<div class='card'></div>\n"),
        ],
    );
    assert_eq!(
        class_edges(&root, "snippets/a.liquid"),
        vec![
            c4(".card", "assets/a.css", "L1"),
            c4(".card", "assets/b.css", "L1")
        ]
    );
}

#[test]
fn css_class_multiline_attribute_with_quotes_inside_a_liquid_tag() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/a.css", ".x {} .y {} .z {}\n"),
            (
                "snippets/a.liquid",
                "<div\n  class=\"x\n    {% if a != \"\" %}y{% endif %}\n    z\">\n",
            ),
        ],
    );
    let rows: Vec<(String, String)> = class_edges(&root, "snippets/a.liquid")
        .into_iter()
        .map(|t| (t.0, t.2))
        .collect();
    assert_eq!(rows, pairs(&[(".x", "L2"), (".y", "L3"), (".z", "L4")]));
}

#[test]
fn css_class_in_comment_schema_and_data_attribute_makes_nothing() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("assets/a.css", ".x {}\n"),
            (
                "snippets/a.liquid",
                "{% comment %}<i class=\"x\">{% endcomment %}<i data-class=\"x\">{% schema %}{\"default\": \"<i class=\\\"x\\\">\"}{% endschema %}\n",
            ),
        ],
    );
    assert_eq!(class_edges(&root, "snippets/a.liquid"), vec![]);
}

#[test]
fn css_class_defined_in_a_stylesheet_block_of_another_liquid_file() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            (
                "sections/s.liquid",
                "<p></p>\n{% stylesheet %}\n.sec-x { color: red }\n{% endstylesheet %}\n",
            ),
            ("snippets/a.liquid", "<div class=\"sec-x nope\"></div>\n"),
        ],
    );
    assert_eq!(
        class_edges(&root, "snippets/a.liquid"),
        vec![c4(".sec-x", "sections/s.liquid", "L1")]
    );
}

#[test]
fn custom_element_scan_of_a_megabyte_of_html_is_fast() {
    let (_d, base) = tmp();
    let body = format!(
        "{}<x-{}\n",
        "<a-b x=1></a-b>\n".repeat(30000),
        "a-".repeat(200000)
    );
    let root = theme(
        &base,
        &[("assets/el.js", EL_JS), ("snippets/big.liquid", &body)],
    );
    let start = Instant::now();
    let result = extract_liquid(&root.join("snippets/big.liquid"));
    assert!(result.get("error").is_none());
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
}
