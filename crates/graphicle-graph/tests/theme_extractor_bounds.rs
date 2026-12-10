//! Bounds of the Shopify theme extractors (Liquid, theme JSON, CSS) that
//! Graphicle holds beyond upstream: no read or probe outside the repository
//! or the theme root, linear time on adversarial single files, and one node
//! per id.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::css::extract_css;
use graphicle::extractors::liquid::{extract_liquid, strip_liquid};
use graphicle::extractors::shopify_theme_json::extract_shopify_theme_json;
use graphicle::ids::make_id;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A theme under `base/theme` with `layout/theme.liquid` and `files`.
fn theme(base: &Path, files: &[(&str, String)]) -> PathBuf {
    let root = base.join("theme");
    write(
        &root.join("layout/theme.liquid"),
        "{{ content_for_layout }}\n",
    );
    for (rel, body) in files {
        write(&root.join(rel), body);
    }
    root
}

fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// `f` on a thread of its own, failed when it runs past two minutes (each
/// input below takes seconds when linear and hours when quadratic).
fn within<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(32 << 20)
        .spawn(move || {
            let _ = send.send(f());
        })
        .unwrap();
    receive
        .recv_timeout(Duration::from_secs(120))
        .unwrap_or_else(|_| panic!("{what}: still running after 120 s"))
}

/// A folder above the repository that holds `layout/theme.liquid` is not
/// taken for the file's theme root: nothing outside the repository is read.
#[test]
fn a_theme_root_above_the_repository_is_not_used() {
    let (_d, base) = tmp();
    write(
        &base.join("layout/theme.liquid"),
        "{{ content_for_layout }}\n",
    );
    write(&base.join("snippets/card.liquid"), "<div>card</div>\n");
    let repo = base.join("repo");
    for dir in [".git/objects", ".git/refs"] {
        fs::create_dir_all(repo.join(dir)).unwrap();
    }
    write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
    let page = repo.join("page.liquid");
    write(&page, "{% render 'card' %}\n");
    let out = extract(
        std::slice::from_ref(&page),
        &ExtractOptions {
            root: Some(repo.clone()),
            use_cache: false,
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let outside = base
        .join("snippets/card.liquid")
        .to_string_lossy()
        .into_owned();
    for edge in arr(&out["edges"]) {
        assert_ne!(edge["target_file"], outside, "{edge}");
        assert_ne!(edge["relation"], "imports", "{edge}");
    }
}

/// Theme files that are links out of the theme root are not read: the
/// settings schema and the default locale (whose keys would otherwise
/// answer whether a key exists in the linked file).
#[cfg(unix)]
#[test]
fn theme_files_linked_out_of_the_root_are_not_read() {
    use graphicle::extractors::liquid::settings_schema;
    let (_d, base) = tmp();
    write(
        &base.join("outside/settings_schema.json"),
        r#"[{"name": "x", "settings": [{"type": "text", "id": "secret_setting"}]}]"#,
    );
    write(
        &base.join("outside/en.default.json"),
        r#"{"a": {"b": "x"}}"#,
    );
    let root = theme(
        &base,
        &[(
            "sections/page.liquid",
            "{{ 'a.b' | t }}\n{{ settings.secret_setting }}\n".into(),
        )],
    );
    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("locales")).unwrap();
    std::os::unix::fs::symlink(
        base.join("outside/settings_schema.json"),
        root.join("config/settings_schema.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        base.join("outside/en.default.json"),
        root.join("locales/en.default.json"),
    )
    .unwrap();
    assert!(settings_schema(&root).is_none());
    let result = extract_liquid(&root.join("sections/page.liquid"));
    let key = make_id(["liquid_t", "a.b"]);
    for node in arr(&result["nodes"]) {
        assert_ne!(node["id"], key.as_str(), "{node}");
    }
    for edge in arr(&result["edges"]) {
        assert_ne!(edge["confidence"], "EXTRACTED", "{edge}");
    }
}

/// Two global setting ids that `make_id` folds together give one node.
#[test]
fn settings_whose_ids_fold_together_give_one_node() {
    let (_d, base) = tmp();
    let root = theme(
        &base,
        &[(
            "config/settings_schema.json",
            r#"[{"name": "x", "settings": [{"type": "text", "id": "a-b"}, {"type": "text", "id": "a_b"}]}]"#
                .into(),
        )],
    );
    let result = extract_shopify_theme_json(&root.join("config/settings_schema.json"));
    let ids: Vec<String> = arr(&result["nodes"])
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    let unique: BTreeSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
}

/// A settings schema past the size the settings index reads yields only its
/// file node.
#[test]
fn an_oversized_settings_schema_is_not_read() {
    let (_d, base) = tmp();
    let mut text = String::from("[{\"name\": \"x\", \"settings\": [");
    let mut k = 0;
    while text.len() <= 8 * 1024 * 1024 {
        text.push_str(&format!("{{\"type\": \"text\", \"id\": \"s{k}\"}},\n"));
        k += 1;
    }
    text.push_str("{\"type\": \"text\", \"id\": \"last\"}]}]\n");
    let root = theme(&base, &[("config/settings_schema.json", text)]);
    let result = within("oversized schema", move || {
        extract_shopify_theme_json(&root.join("config/settings_schema.json"))
    });
    assert_eq!(arr(&result["nodes"]).len(), 1, "{}", result["nodes"]);
    assert!(arr(&result["edges"]).is_empty());
}

/// `strip_liquid` takes any fill without panicking and keeps the length.
#[test]
fn strip_liquid_takes_any_fill() {
    for fill in ["", "0", "00", "é", "é0x"] {
        let out = strip_liquid("a{{é}}b{{}}c", fill, false);
        assert_eq!(out.len(), "a{{é}}b{{}}c".len(), "{fill:?}");
    }
}

/// Single files built to make the extractors quadratic run in linear time:
/// unclosed `schema`, `raw` and `doc` openers, unclosed `javascript` and
/// `stylesheet` openers in the files the theme indexes, a CSS identifier
/// the selector scan rejects, and schemas, settings and translation keys by
/// the ten thousand.
#[test]
fn adversarial_theme_files_take_linear_time() {
    let (_d, base) = tmp();
    let many = |unit: &str, n: usize| unit.repeat(n);
    let mut blocks = String::from("{% schema %}{\"name\": \"s\", \"blocks\": [");
    for k in 0..20_000 {
        blocks.push_str(&format!("{{\"type\": \"b{k}\"}},\n"));
    }
    blocks.push_str("{\"type\": \"@theme\"}], \"enabled_on\": {\"templates\": [");
    for k in 0..20_000 {
        blocks.push_str(&format!("\"t{k}\",\n"));
    }
    blocks.push_str("\"last\"]}}{% endschema %}\n");
    let mut settings = String::from("[{\"name\": \"x\", \"settings\": [");
    for k in 0..60_000 {
        settings.push_str(&format!(
            "{{\"type\": \"text\", \"id\": \"s{k}\", \"label\": \"t:k{k}\"}},\n"
        ));
    }
    settings.push_str("{\"type\": \"text\", \"id\": \"last\"}]}]\n");
    let root = theme(
        &base,
        &[
            ("sections/schemas.liquid", many("{% schema %}", 80_000)),
            (
                "sections/raw.liquid",
                many("{% raw %}<a class=\"x\">", 50_000),
            ),
            ("sections/doc.liquid", many("{% doc %}x", 80_000)),
            (
                "sections/scripts.liquid",
                many("{% javascript %}customElements ", 50_000),
            ),
            (
                "sections/styles.liquid",
                many("{% stylesheet %}.a{}", 50_000),
            ),
            (
                "sections/page.liquid",
                "<my-el class=\"a\"></my-el>\n{{ settings.s1 }}\n".into(),
            ),
            ("sections/blocks.liquid", blocks),
            (
                "assets/rejected.css",
                format!(
                    "1{} {{}}\n\\.{} {{}}\n",
                    "a-".repeat(250_000),
                    "a\\.".repeat(150_000)
                ),
            ),
            ("config/settings_schema.json", settings),
        ],
    );
    for rel in [
        "sections/schemas.liquid",
        "sections/raw.liquid",
        "sections/doc.liquid",
        "sections/page.liquid",
        "sections/blocks.liquid",
    ] {
        let path = root.join(rel);
        let result = within(rel, move || extract_liquid(&path));
        assert!(result.get("error").is_none(), "{rel}: {}", result["error"]);
    }
    let css = root.join("assets/rejected.css");
    within("rejected.css", move || extract_css(&css));
    let schema = root.join("config/settings_schema.json");
    let result = within("settings_schema.json", move || {
        extract_shopify_theme_json(&schema)
    });
    assert!(arr(&result["nodes"]).len() > 60_000);
}

/// A folder above an extraction root the caller named is not taken for a
/// file's theme root, in a folder that is in no repository either.
#[test]
fn a_theme_root_above_a_named_extraction_root_is_not_used() {
    let (_d, base) = tmp();
    write(
        &base.join("layout/theme.liquid"),
        "{{ content_for_layout }}\n",
    );
    write(&base.join("snippets/card.liquid"), "<div>card</div>\n");
    let page = base.join("sections/page.liquid");
    write(&page, "{% render 'card' %}\n");
    let out = extract(
        std::slice::from_ref(&page),
        &ExtractOptions {
            root: Some(base.join("sections")),
            use_cache: false,
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let outside = base
        .join("snippets/card.liquid")
        .to_string_lossy()
        .into_owned();
    for edge in arr(&out["edges"]) {
        assert_ne!(edge["target_file"], outside, "{edge}");
        assert_ne!(edge["relation"], "imports", "{edge}");
    }
}

/// Inside a repository, extracting a subfolder of a theme finds the theme
/// folder above it, up to the repository's root: the snippet it renders
/// is linked.
#[test]
fn a_subfolder_extraction_in_a_repository_finds_the_theme_above_it() {
    let (_d, base) = tmp();
    let repo = base.join("repo");
    for dir in [".git/objects", ".git/refs"] {
        fs::create_dir_all(repo.join(dir)).unwrap();
    }
    write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
    write(
        &repo.join("layout/theme.liquid"),
        "{{ content_for_layout }}\n",
    );
    write(&repo.join("snippets/card.liquid"), "<div>card</div>\n");
    let page = repo.join("sections/page.liquid");
    write(&page, "{% render 'card' %}\n");
    let out = extract(
        std::slice::from_ref(&page),
        &ExtractOptions {
            root: Some(repo.join("sections")),
            use_cache: false,
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        arr(&out["edges"])
            .iter()
            .any(|edge| edge["relation"] == "imports"),
        "{out}"
    );
}

/// A file named through a link to its repository is bounded by that
/// repository like a file named by its own path: the folder above the
/// repository is not taken for its theme root.
#[cfg(unix)]
#[test]
fn a_file_named_through_a_link_keeps_its_repository_bound() {
    let (_d, base) = tmp();
    write(
        &base.join("layout/theme.liquid"),
        "{{ content_for_layout }}\n",
    );
    write(&base.join("snippets/card.liquid"), "<div>card</div>\n");
    let repo = base.join("repo");
    for dir in [".git/objects", ".git/refs"] {
        fs::create_dir_all(repo.join(dir)).unwrap();
    }
    write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
    write(&repo.join("sections/page.liquid"), "{% render 'card' %}\n");
    std::os::unix::fs::symlink(&repo, base.join("alias")).unwrap();
    let page = base.join("alias/sections/page.liquid");
    let out = extract(
        std::slice::from_ref(&page),
        &ExtractOptions {
            use_cache: false,
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let outside = base
        .join("snippets/card.liquid")
        .to_string_lossy()
        .into_owned();
    for edge in arr(&out["edges"]) {
        assert_ne!(edge["target_file"], outside, "{edge}");
        assert_ne!(edge["relation"], "imports", "{edge}");
    }
}

/// A schema whose string holds `\"t:` 300,000 times (each one a place a
/// key's quoted text could start) is searched for its keys in linear time.
#[test]
fn escaped_key_openers_in_a_schema_take_linear_time() {
    let (_d, base) = tmp();
    let info = "\\\"t:".repeat(300_000);
    let root = theme(
        &base,
        &[
            (
                "sections/keys.liquid",
                format!(
                    "{{% schema %}}\n{{\"name\": \"t:a\", \"info\": \"{info}\"}}\n{{% endschema %}}\n"
                ),
            ),
            ("locales/en.default.schema.json", r#"{"a": "A"}"#.into()),
        ],
    );
    let path = root.join("sections/keys.liquid");
    let result = within("schema keys", move || extract_liquid(&path));
    assert!(result.get("error").is_none(), "{}", result["error"]);
    let key = make_id(["liquid_t_schema", "a"]);
    assert!(
        arr(&result["edges"])
            .iter()
            .any(|e| e["target"] == key.as_str()),
        "{}",
        result["edges"]
    );
}
