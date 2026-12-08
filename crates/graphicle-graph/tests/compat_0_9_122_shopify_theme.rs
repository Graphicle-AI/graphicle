// Adapted from Graphify 0.9.122 (87ee523d, #5553 #5554 #5555 #5557),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_css_extractor.py, tests/test_shopify_theme_json_extractor.py,
// tests/test_affected_cli.py, tests/test_liquid_extractor.py
//! Shopify themes beyond `.liquid`: CSS selectors (a pure scanner, node
//! shape and theme gating), theme JSON templates, section groups and
//! settings files placing sections and blocks, and the folded-edge lines and
//! node warnings `affected` and `explain` print.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::css::{css_result, css_selector_id, css_selectors, extract_css};
use graphicle::extractors::liquid::extract_liquid;
use graphicle::extractors::shopify_theme_json::{
    extract_shopify_theme_json, is_shopify_theme_json_path,
};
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
fn sel(text: &str) -> Vec<(String, usize)> {
    css_selectors(text)
}
fn sl(items: &[(&str, usize)]) -> Vec<(String, usize)> {
    items.iter().map(|(a, b)| (a.to_string(), *b)).collect()
}
fn slack() -> f64 {
    if cfg!(debug_assertions) { 5.0 } else { 1.0 }
}

// -- CSS selectors ------------------------------------------------------------

#[test]
fn pseudo_classes_never_produce_a_selector() {
    let found = sel("a:first-child {}\n.btn:focus-visible, .card-x:hover {}\n:focus-visible {}\n");
    assert_eq!(found, sl(&[(".btn", 2), (".card-x", 2)]));
    let labels: String = found
        .iter()
        .map(|f| f.0.clone())
        .collect::<Vec<_>>()
        .join(" ");
    for word in ["first-child", "focus-visible", "hover"] {
        assert!(!labels.contains(word));
    }
}

#[test]
fn media_blocks_comments_strings_and_numbers() {
    let text = "a:first-child {}\n.btn:focus-visible, .card-x:hover { margin: .5em; content: \".no\"; }\n@media (min-width: 750px) { .foo--bar {} }\nx-popover[open] {}\n/* .no {} */\n";
    assert_eq!(
        sel(text),
        sl(&[
            (".btn", 2),
            (".card-x", 2),
            (".foo--bar", 3),
            ("x-popover", 4)
        ])
    );
}

#[test]
fn every_occurrence_is_returned_with_its_line() {
    assert_eq!(
        sel(".flag {}\n\n\n\n.flag { color: red }\n"),
        sl(&[(".flag", 1), (".flag", 5)])
    );
}

#[test]
fn compound_ids_and_functional_pseudos() {
    let text = "#main.wide > .row:not(.hidden) {}\n.a:nth-child(2n+1):lang(en-US) {}\n";
    assert_eq!(
        sel(text),
        sl(&[
            ("#main", 1),
            (".wide", 1),
            (".row", 1),
            (".hidden", 1),
            (".a", 2)
        ])
    );
}

#[test]
fn custom_element_type_selector_keeps_no_angle_brackets() {
    assert_eq!(
        sel("cart-drawer .item, div {}\n::-webkit-scrollbar {}\n"),
        sl(&[("cart-drawer", 1), (".item", 1)])
    );
}

#[test]
fn unterminated_comment_and_string_do_not_hang_or_leak() {
    assert_eq!(sel(".ok {}\n/* .gone {}\n"), sl(&[(".ok", 1)]));
    assert_eq!(sel(".ok {}\n\"unterminated .gone {}\n"), sl(&[(".ok", 1)]));
}

#[test]
fn megabyte_of_css_is_fast() {
    let text = format!(
        "{}{}{}",
        "/*".repeat(100),
        ".a-b:hover > .c { color: red; }\n".repeat(30000),
        "{{".repeat(1000)
    );
    let start = Instant::now();
    let found = sel(&text);
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
    // The leading unterminated comment swallows the rest.
    assert_eq!(found, vec![]);
    let text = format!(
        "{}{}",
        ".a-b:hover > .c { color: red; }\n".repeat(30000),
        "{{".repeat(1000)
    );
    let start = Instant::now();
    let found = sel(&text);
    assert!(start.elapsed().as_secs_f64() < 2.0 * slack());
    assert_eq!(found[0], (".a-b".to_string(), 1));
}

#[test]
fn selector_id_distinguishes_kinds_and_dash_underscore() {
    let ids: BTreeSet<String> = [".btn", "#btn", ".btn-x", ".btn_x", "btn-x"]
        .iter()
        .map(|sel| css_selector_id("/t/assets/a.css", sel))
        .collect();
    assert_eq!(ids.len(), 5);
    assert_eq!(
        css_selector_id("/t/assets/a.css", ".btn"),
        css_selector_id("/t/assets/a.css", ".btn")
    );
}

#[test]
fn css_result_one_node_per_selector_one_edge_per_line() {
    let (_d, base) = tmp();
    let path = base.join("assets/a.css");
    let result = css_result(&path, ".flag {}\n.x-y {}\n.flag {}\n");
    let mut labels: Vec<String> = arr(&result["nodes"])
        .iter()
        .map(|n| s(&n["label"]))
        .filter(|l| l != "a.css")
        .collect();
    labels.sort();
    assert_eq!(labels, [".flag", ".x-y"]);
    let flag = arr(&result["nodes"])
        .into_iter()
        .find(|n| n["label"] == ".flag")
        .unwrap();
    assert_eq!(flag["source_location"], "L1");
    let edges: Vec<Value> = arr(&result["edges"])
        .into_iter()
        .filter(|e| e["target"] == flag["id"])
        .collect();
    let mut locations: Vec<String> = edges.iter().map(|e| s(&e["source_location"])).collect();
    locations.sort();
    assert_eq!(locations, ["L1", "L3"]);
    assert!(edges.iter().all(|e| e["relation"] == "contains"));
}

fn theme_with(base: &Path, rel: &str, body: &str) -> PathBuf {
    let root = theme(base, &[(rel, body)]);
    root.join(rel)
}

#[test]
fn theme_css_asset_yields_selector_nodes_with_lines() {
    let (_d, base) = tmp();
    let css = theme_with(&base, "assets/base.css", ".top {}\n\n.btn:hover {}\n");
    let result = extract_css(&css);
    assert!(result.get("error").is_none());
    let nodes: BTreeMap<String, Value> = arr(&result["nodes"])
        .into_iter()
        .map(|n| (s(&n["label"]), n["source_location"].clone()))
        .collect();
    assert_eq!(nodes[".top"], "L1");
    assert_eq!(nodes[".btn"], "L3");
}

#[test]
fn non_theme_css_yields_no_nodes_and_is_marked_skipped() {
    let (_d, base) = tmp();
    let css = base.join("site/main.css");
    write(&css, ".a {}\n.b {}\n");
    let result = extract_css(&css);
    assert_eq!(result["nodes"], json!([]));
    assert_eq!(result["edges"], json!([]));
    assert!(result["skipped"].as_str().is_some_and(|s| !s.is_empty()));
}

#[test]
fn non_theme_repo_graph_is_unchanged_by_css_support() {
    let (_d, base) = tmp();
    let repo = base.join("repo");
    write(&repo.join("app.py"), "def f():\n    return 1\n");
    write(&repo.join("style.css"), ".a {}\n.b:hover {}\n");
    let opts = ExtractOptions::default();
    let with_css = extract(&[repo.join("app.py"), repo.join("style.css")], &opts).unwrap();
    let without_css = extract(&[repo.join("app.py")], &opts).unwrap();
    assert_eq!(
        arr(&with_css["nodes"]).len(),
        arr(&without_css["nodes"]).len()
    );
    assert_eq!(
        arr(&with_css["edges"]).len(),
        arr(&without_css["edges"]).len()
    );
}

#[test]
fn css_is_registered_for_extraction_and_detection() {
    let (_d, base) = tmp();
    assert_eq!(graphicle::analyze::file_category("assets/base.css"), "code");
    let css = theme_with(&base, "assets/base.css", ".top {}\n.btn:hover {}\n");
    let result = extract(&[css], &ExtractOptions::default()).unwrap();
    let labels: BTreeSet<String> = arr(&result["nodes"])
        .iter()
        .map(|n| s(&n["label"]))
        .collect();
    assert!(
        labels.contains(".top") && labels.contains(".btn"),
        "{labels:?}"
    );
}

#[test]
fn escaped_class_names_are_returned_unescaped() {
    assert_eq!(
        css_selectors(".md\\:flex { a: b }\n.w-1\\/2 { a: b }\n"),
        sl(&[(".md:flex", 1), (".w-1/2", 2)])
    );
}

// -- theme JSON ---------------------------------------------------------------

fn kind_of(path: &Path) -> Option<String> {
    graphicle::extract::get_extractor(path)
}

fn json_run(root: &Path, rel: &str) -> Value {
    let path = root.join(rel);
    let kind = kind_of(&path).expect("an extractor");
    let result = if kind == "shopify_theme_json" {
        extract_shopify_theme_json(&path)
    } else {
        graphicle::extractors::extract(&kind, &path).unwrap()
    };
    assert!(result.get("error").is_none(), "{result}");
    result
}

/// Theme-relative target files of the EXTRACTED edges, in order.
fn placed(root: &Path, rel: &str) -> Vec<String> {
    arr(&json_run(root, rel)["edges"])
        .iter()
        .filter(|e| e["confidence"] == "EXTRACTED" && e["target_file"].is_string())
        .map(|e| {
            Path::new(&s(&e["target_file"]))
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn json_unresolved(root: &Path, rel: &str) -> Vec<(String, String)> {
    let result = json_run(root, rel);
    let nodes: BTreeMap<String, Value> = arr(&result["nodes"])
        .into_iter()
        .map(|n| (s(&n["id"]), n))
        .collect();
    arr(&result["edges"])
        .iter()
        .filter(|e| e["confidence"] == "AMBIGUOUS")
        .map(|e| {
            let n = &nodes[&s(&e["target"])];
            (s(&n["ref_kind"]), s(&n["label"]))
        })
        .collect()
}

#[test]
fn settings_schema_file_node_contains_each_setting() {
    let (_d, base) = tmp();
    let schema = "/* c */\n[{\"name\": \"theme_info\"},\n {\"name\": \"G\", \"settings\": [\n  {\"type\": \"header\", \"content\": \"H\"},\n  {\"type\": \"checkbox\", \"id\": \"show_breadcrumbs\"}\n ]}]\n";
    let root = theme(&base, &[("config/settings_schema.json", schema)]);
    let result = json_run(&root, "config/settings_schema.json");
    let nodes: BTreeMap<String, Value> = arr(&result["nodes"])
        .into_iter()
        .map(|n| (s(&n["id"]), n))
        .collect();
    let file_id = make_id([p(&root.join("config/settings_schema.json"))]);
    let contained: Vec<&Value> = arr(&result["edges"])
        .iter()
        .filter(|e| s(&e["source"]) == file_id && e["relation"] == "contains")
        .map(|e| &nodes[&s(&e["target"])])
        .collect::<Vec<_>>();
    assert_eq!(
        contained.iter().map(|n| s(&n["label"])).collect::<Vec<_>>(),
        ["settings.show_breadcrumbs"]
    );
    assert_eq!(contained[0]["source_location"], "L5");
    assert_eq!(
        PathBuf::from(s(&contained[0]["source_file"])),
        root.join("config/settings_schema.json")
    );
}

#[test]
fn registered() {
    assert!(graphicle::extractors::registered_languages().contains(&"shopify_theme_json"));
}

#[test]
fn tracer_template_reaches_affected() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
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
                "/*\n * IMPORTANT: The contents of this file are auto-generated.\n */\n{\n  \"sections\": {\n    \"main\": {\n      \"type\": \"featured\",\n      \"settings\": {}\n    }\n  },\n  \"order\": [\"main\"]\n}\n",
            ),
        ],
    );
    let files: Vec<PathBuf> = [
        "layout/theme.liquid",
        "sections/featured.liquid",
        "snippets/card.liquid",
        "sections/header-group.json",
        "templates/index.json",
    ]
    .iter()
    .map(|r| root.join(r))
    .collect();
    let opts = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        ..Default::default()
    };
    let mut data = extract(&files, &opts).unwrap();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    let graph = graphicle::build_from_json(&mut data, true, None, &mut diagnostics).unwrap();
    let seed = graph
        .nodes()
        .iter()
        .find(|n| {
            s(n.attributes.get("source_file").unwrap_or(&Value::Null))
                .ends_with("sections/featured.liquid")
                && n.attributes.get("label") == Some(&json!("featured.liquid"))
        })
        .map(|n| s(&n.id))
        .unwrap();
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let sources: BTreeSet<String> =
        graphicle::affected::affected_nodes(&graph, &seed, &relations, 2)
            .unwrap()
            .into_iter()
            .map(|h| {
                let i = graph.node_index(&json!(h.node_id)).unwrap();
                s(graph.nodes()[i]
                    .attributes
                    .get("source_file")
                    .unwrap_or(&Value::Null))
            })
            .collect();
    assert!(
        sources.iter().any(|s| s.ends_with("templates/index.json")),
        "{sources:?}"
    );
}

#[test]
fn template_with_schema_key_routes_to_theme_extractor() {
    let (_d, base) = tmp();
    let template = json!({"$schema": "https://example.invalid/schema.json", "sections": {"a": {"type": "hero"}}}).to_string();
    let root = theme(
        &base,
        &[
            ("sections/hero.liquid", ""),
            ("templates/index.json", &template),
        ],
    );
    assert_eq!(
        kind_of(&root.join("templates/index.json")).as_deref(),
        Some("shopify_theme_json")
    );
    assert_eq!(
        placed(&root, "templates/index.json"),
        ["sections/hero.liquid"]
    );
}

#[test]
fn banner_is_ignored() {
    let (_d, base) = tmp();
    let body = format!(
        "/* auto-generated */\n{}",
        json!({"sections": {"a": {"type": "hero"}}})
    );
    let root = theme(
        &base,
        &[("sections/hero.liquid", ""), ("templates/page.json", &body)],
    );
    assert_eq!(
        placed(&root, "templates/page.json"),
        ["sections/hero.liquid"]
    );
}

#[test]
fn group_and_context_variant() {
    let (_d, base) = tmp();
    let group = json!({"sections": {"h": {"type": "header"}}, "order": ["h"]}).to_string();
    let root = theme(
        &base,
        &[
            ("sections/header.liquid", ""),
            ("sections/header-group.json", &group),
            ("sections/header-group.context.market-a.json", &group),
        ],
    );
    assert_eq!(
        placed(&root, "sections/header-group.json"),
        ["sections/header.liquid"]
    );
    assert_eq!(
        placed(&root, "sections/header-group.context.market-a.json"),
        ["sections/header.liquid"]
    );
}

#[test]
fn empty_and_layout_only_templates_give_only_the_file_node() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("templates/a.json", "{\"sections\": {}, \"order\": []}"),
            ("templates/b.json", "{\"layout\": \"alternate\"}"),
        ],
    );
    for rel in ["templates/a.json", "templates/b.json"] {
        let result = json_run(&root, rel);
        assert_eq!(arr(&result["nodes"]).len(), 1);
        assert_eq!(result["edges"], json!([]));
    }
}

#[test]
fn unparsable_json_gives_only_the_file_node() {
    let (_d, base) = tmp();
    let root = theme(&base, &[("templates/a.json", "{ not json")]);
    let result = json_run(&root, "templates/a.json");
    assert_eq!(arr(&result["nodes"]).len(), 1);
    assert_eq!(result["edges"], json!([]));
}

#[test]
fn key_order_does_not_change_extraction() {
    let (_d, base) = tmp();
    let one = r#"{"sections": {"x": {"type": "b", "blocks": {"m": {"type": "card"}}}, "y": {"type": "a"}}}"#;
    let two = r#"{"sections": {"y": {"type": "a"}, "x": {"blocks": {"m": {"type": "card"}}, "type": "b"}}}"#;
    let root = theme(
        &base,
        &[
            ("sections/a.liquid", ""),
            ("sections/b.liquid", ""),
            ("blocks/card.liquid", ""),
            ("templates/one.json", one),
            ("templates/two.json", two),
        ],
    );
    let shape = |rel: &str| -> Vec<(String, String, String)> {
        arr(&json_run(&root, rel)["edges"])
            .iter()
            .map(|e| {
                let name = Path::new(&s(&e["target_file"]))
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                (s(&e["relation"]), name, s(&e["source_location"]))
            })
            .collect()
    };
    assert_eq!(shape("templates/one.json"), shape("templates/two.json"));
    assert_eq!(shape("templates/one.json").len(), 3);
}

#[test]
fn nested_blocks_link_only_existing_block_files() {
    let (_d, base) = tmp();
    let template = json!({"sections": {"s": {"type": "a", "blocks": {
        "b1": {"type": "card", "blocks": {"deep": {"type": "card"}}},
        "b2": {"type": "local-only"},
        "b3": {"type": "@app"},
    }}}})
    .to_string();
    let root = theme(
        &base,
        &[
            ("sections/a.liquid", ""),
            ("blocks/card.liquid", ""),
            ("templates/t.json", &template),
        ],
    );
    assert_eq!(
        placed(&root, "templates/t.json"),
        ["sections/a.liquid", "blocks/card.liquid"]
    );
    assert_eq!(json_unresolved(&root, "templates/t.json"), vec![]);
}

#[test]
fn app_section_ignored_and_missing_section_unresolved() {
    let (_d, base) = tmp();
    let template = json!({"sections": {"a": {"type": "shopify://apps/x/blocks/y/abc"}, "b": {"type": "ghost"}}}).to_string();
    let root = theme(&base, &[("templates/t.json", &template)]);
    assert_eq!(placed(&root, "templates/t.json"), Vec::<String>::new());
    assert_eq!(
        json_unresolved(&root, "templates/t.json"),
        vec![("section".to_string(), "sections/ghost.liquid".to_string())]
    );
}

#[test]
fn builtin_blocks_section_is_not_a_missing_file_but_its_blocks_link() {
    let (_d, base) = tmp();
    let template =
        json!({"sections": {"s": {"type": "_blocks", "blocks": {"b": {"type": "card"}}}}})
            .to_string();
    let root = theme(
        &base,
        &[("blocks/card.liquid", ""), ("templates/t.json", &template)],
    );
    assert_eq!(placed(&root, "templates/t.json"), ["blocks/card.liquid"]);
    assert_eq!(json_unresolved(&root, "templates/t.json"), vec![]);
}

#[test]
fn unsafe_section_type_gets_nothing() {
    let (_d, base) = tmp();
    let template = json!({"sections": {"a": {"type": "../layout/theme"}}}).to_string();
    let root = theme(&base, &[("templates/t.json", &template)]);
    assert_eq!(json_run(&root, "templates/t.json")["edges"], json!([]));
}

#[test]
fn json_outside_a_theme_keeps_generic_routing() {
    let (_d, base) = tmp();
    let f = base.join("repo/templates/x.json");
    write(
        &f,
        &json!({"sections": {"a": {"type": "hero"}}}).to_string(),
    );
    assert_eq!(kind_of(&f).as_deref(), Some("json"));
}

#[test]
fn depth_and_unrelated_json_are_not_routed() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[
            ("templates/customers/login.json", "{}"),
            ("templates/a/b/too-deep.json", "{}"),
            ("locales/en.default.json", "{}"),
            ("config/settings_data.json", "{}"),
            ("sections/nested/x.json", "{}"),
        ],
    );
    assert!(is_shopify_theme_json_path(
        &root.join("templates/customers/login.json")
    ));
    assert!(!is_shopify_theme_json_path(
        &root.join("templates/a/b/too-deep.json")
    ));
    assert!(!is_shopify_theme_json_path(
        &root.join("locales/en.default.json")
    ));
    assert!(is_shopify_theme_json_path(
        &root.join("config/settings_data.json")
    ));
    assert!(!is_shopify_theme_json_path(&root.join("config/other.json")));
    assert!(!is_shopify_theme_json_path(
        &root.join("sections/nested/x.json")
    ));
}

#[test]
fn settings_data_places_current_and_preset_sections() {
    let (_d, base) = tmp();
    let data = json!({
        "current": {
            "sections": {"a": {"type": "hero", "blocks": {"b": {"type": "card"}, "c": {"type": "@app"}}}},
            "order": ["a"],
            "color": "#fff",
        },
        "presets": {"Alt": {"sections": {"x": {"type": "footer"}}}},
    })
    .to_string();
    let root = theme(
        &base,
        &[
            ("sections/hero.liquid", ""),
            ("sections/footer.liquid", ""),
            ("blocks/card.liquid", ""),
            ("config/settings_data.json", &data),
        ],
    );
    assert_eq!(
        kind_of(&root.join("config/settings_data.json")).as_deref(),
        Some("shopify_theme_json")
    );
    assert_eq!(
        placed(&root, "config/settings_data.json"),
        [
            "sections/hero.liquid",
            "blocks/card.liquid",
            "sections/footer.liquid"
        ]
    );
    assert_eq!(json_unresolved(&root, "config/settings_data.json"), vec![]);
    let root2 = theme(
        &base.join("s"),
        &[(
            "config/settings_data.json",
            r#"{"current": "Default", "presets": {}}"#,
        )],
    );
    assert_eq!(
        arr(&json_run(&root2, "config/settings_data.json")["edges"]).len(),
        0
    );
}

fn schema_locale() -> String {
    json!({"sections": {"featured": {"name": "Featured"}}, "settings": {"colors": "Colors"}})
        .to_string()
}

#[test]
fn schema_t_keys_in_liquid_schema_and_settings_schema() {
    let (_d, base) = tmp();
    let l = schema_locale();
    let settings = json!([{"name": "t:settings.colors"}, {"name": "t:settings.gone"}]).to_string();
    let root = theme(
        &base,
        &[
            ("locales/en.default.schema.json", &l),
            (
                "sections/featured.liquid",
                "{% schema %}\n{\"name\": \"t:sections.featured.name\", \"settings\": [{\"label\": \"t:sections.nope.label\"}]}\n{% endschema %}\n",
            ),
            ("config/settings_schema.json", &settings),
        ],
    );
    let liquid = extract_liquid(&root.join("sections/featured.liquid"));
    let by_target: BTreeMap<String, Value> = arr(&liquid["edges"])
        .into_iter()
        .map(|e| (s(&e["target"]), e))
        .collect();
    let ok = make_id(["liquid_t_schema", "sections.featured.name"]);
    assert_eq!(by_target[&ok]["relation"], "references");
    assert_eq!(by_target[&ok]["confidence"], "EXTRACTED");
    let kinds = |r: &Value| {
        arr(&r["nodes"])
            .iter()
            .filter(|n| n["unresolved"] == true)
            .map(|n| s(&n["ref_kind"]))
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(&liquid), ["schema_t"]);
    let settings = json_run(&root, "config/settings_schema.json");
    let ids: BTreeSet<String> = arr(&settings["edges"])
        .iter()
        .filter(|e| e["confidence"] == "EXTRACTED")
        .map(|e| s(&e["target"]))
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from([make_id(["liquid_t_schema", "settings.colors"])])
    );
    assert_eq!(kinds(&settings), ["schema_t"]);
}

#[test]
fn schema_t_keys_need_exactly_one_default_schema_locale() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "sections/featured.liquid",
            "{% schema %}{\"name\": \"t:sections.featured.name\"}{% endschema %}",
        )],
    );
    assert_eq!(
        extract_liquid(&root.join("sections/featured.liquid"))["edges"],
        json!([])
    );
    write(
        &root.join("locales/en.default.schema.json"),
        &schema_locale(),
    );
    write(
        &root.join("locales/fr.default.schema.json"),
        &schema_locale(),
    );
    assert_eq!(
        extract_liquid(&root.join("sections/featured.liquid"))["edges"],
        json!([])
    );
}

// -- affected / explain -------------------------------------------------------

fn cli(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn write_graph(path: &Path, nodes: Value, links: Value) {
    write(path, &json!({"directed": true, "multigraph": false, "graph": {}, "nodes": nodes, "links": links}).to_string());
}

#[test]
fn affected_lists_every_call_line_of_an_edge_ascending() {
    let (_d, base) = tmp();
    let gp = base.join("graph.json");
    write_graph(
        &gp,
        json!([
            {"id": "caller", "label": "caller.liquid", "source_file": "snippets/caller.liquid", "source_location": "L1"},
            {"id": "callee", "label": "callee.liquid", "source_file": "snippets/callee.liquid", "source_location": "L1"},
        ]),
        json!([{
            "source": "caller", "target": "callee", "relation": "renders", "confidence": "EXTRACTED",
            "source_file": "snippets/caller.liquid", "source_location": "L100",
            "also_seen": [
                {"confidence": "EXTRACTED", "source_file": "snippets/caller.liquid", "source_location": "L58"},
                {"confidence": "EXTRACTED", "source_file": "snippets/other.liquid", "source_location": "L7"},
            ],
        }]),
    );
    let out = cli(&[
        "affected",
        "callee.liquid",
        "--relation",
        "renders",
        "--graph",
        &p(&gp),
    ]);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("snippets/caller.liquid:L58,L100"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("L7"), "{}", out.stdout);
}

#[test]
fn affected_single_line_edge_keeps_plain_format() {
    let (_d, base) = tmp();
    let gp = base.join("graph.json");
    write_graph(
        &gp,
        json!([
            {"id": "loader", "label": "_load_apollo_app_state()", "source_file": "apollo_pipeline_status.py", "source_location": "L90"},
            {"id": "transition", "label": "transition_state()", "source_file": "state.py", "source_location": "L56"},
        ]),
        json!([{
            "source": "loader", "target": "transition", "relation": "calls", "context": "call",
            "confidence": "EXTRACTED", "source_file": "apollo_pipeline_status.py", "source_location": "L158",
        }]),
    );
    let out = cli(&["affected", "transition_state", "--graph", &p(&gp)]);
    assert!(
        format!("{}\n", out.stdout).contains("apollo_pipeline_status.py:L158\n"),
        "{}",
        out.stdout
    );
}

fn class_theme_graph(base: &Path, with_css: bool) -> graphicle::graph::Graph {
    let root = base.join(if with_css { "with" } else { "without" });
    let mut files = vec![
        ("layout/theme.liquid", "{{ content_for_layout }}\n"),
        (
            "sections/main.liquid",
            "{% render 'card' %}\n<div class=\"btn\"></div>\n",
        ),
        (
            "snippets/card.liquid",
            "<a class=\"btn\"></a>\n{% stylesheet %}\n.card-x { color: red }\n{% endstylesheet %}\n",
        ),
        ("snippets/other.liquid", "<i class=\"btn card-x\"></i>\n"),
    ];
    if with_css {
        files.push(("assets/base.css", ".btn { color: red }\n"));
    }
    let mut paths = vec![];
    for (rel, text) in files {
        write(&root.join(rel), text);
        paths.push(root.join(rel));
    }
    paths.sort();
    let opts = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        ..Default::default()
    };
    let mut data = extract(&paths, &opts).unwrap();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    graphicle::build_from_json(&mut data, true, None, &mut diagnostics).unwrap()
}

fn affected_sources(graph: &graphicle::graph::Graph, label: &str) -> BTreeSet<String> {
    let seed = graph
        .nodes()
        .iter()
        .find(|n| n.attributes.get("label") == Some(&json!(label)))
        .map(|n| s(&n.id))
        .unwrap();
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    graphicle::affected::affected_nodes(graph, &seed, &relations, 2)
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

#[test]
fn affected_of_a_liquid_file_does_not_grow_with_css_class_edges() {
    let (_d, base) = tmp();
    let without = affected_sources(&class_theme_graph(&base, false), "card.liquid");
    let with_css = affected_sources(&class_theme_graph(&base, true), "card.liquid");
    assert_eq!(with_css.len(), without.len(), "{with_css:?} {without:?}");
    assert!(with_css.iter().any(|s| s.ends_with("sections/main.liquid")));
}

#[test]
fn affected_of_a_css_file_lists_the_liquid_that_uses_its_classes() {
    let (_d, base) = tmp();
    let sources = affected_sources(&class_theme_graph(&base, true), "base.css");
    assert!(
        sources.iter().any(|s| s.ends_with("sections/main.liquid")),
        "{sources:?}"
    );
    assert!(
        sources.iter().any(|s| s.ends_with("snippets/card.liquid")),
        "{sources:?}"
    );
}

#[test]
fn metafield_warning_shows_in_explain() {
    let (_d, base) = tmp();
    let gp = base.join("graph.json");
    write_graph(
        &gp,
        json!([{"id": "ref_a", "label": "metafields.ns.k", "file_type": "concept", "warning": "not defined in .shopify/metafields.json"}]),
        json!([]),
    );
    let out = cli(&["explain", "metafields.ns.k", "--graph", &p(&gp)]);
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert!(
        out.stdout
            .contains("warning: not defined in .shopify/metafields.json"),
        "{}",
        out.stdout
    );
}

#[test]
fn edge_lines_list_the_edge_file_lines_ascending() {
    let edge = json!({
        "source_file": "a.liquid", "source_location": "L100",
        "also_seen": [
            {"source_file": "a.liquid", "source_location": "L58"},
            {"source_file": "b.liquid", "source_location": "L7"},
            {"source_location": "L9"},
            {"source_file": "a.liquid", "source_location": "100"},
        ],
    });
    let map = edge.as_object().unwrap();
    assert_eq!(graphicle::build::edge_lines(map), [9, 58, 100]);
}
