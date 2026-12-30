#[cfg(unix)]
use graphicle::{build::Diagnostics, cluster, export, path_guard, paths, wiki};
use graphicle::{
    detect, extractors, graph::Graph, manifest_ingest, reflect, retrieve, sections, serve,
    serve_search::SearchIndex,
};
use serde_json::{Map, Value, json};
#[cfg(unix)]
use std::collections::BTreeMap;
use std::fs;

#[cfg(unix)]
fn node_attrs(entries: &[(&str, Value)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (k, v) in entries {
        map.insert((*k).to_string(), v.clone());
    }
    map
}

fn minimal_graph(nodes: Vec<Value>) -> Graph {
    Graph::from_node_link_owned(
        json!({
            "directed": true,
            "multigraph": false,
            "nodes": nodes,
            "links": []
        }),
        "links",
    )
    .unwrap()
}

#[test]
fn finding_1_and_8_root_markers_and_source_reads_are_confined_and_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let top = graphicle::path_guard::resolve_missing(&real).unwrap();
    let proj = top.join("proj");
    let out = proj.join(".graphicle");
    let sub = proj.join("packages/app");
    let outside = top.join("outside");
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let gp = out.join("graph.json");
    fs::write(
        &gp,
        r#"{"directed":true,"multigraph":false,"nodes":[],"links":[]}"#,
    )
    .unwrap();

    // Confined subdirectory with UTF-8 BOM is honored.
    fs::write(
        out.join(".graphicle_root"),
        format!("\u{feff}{}\n", sub.display()),
    )
    .unwrap();
    assert_eq!(sections::section_root(&gp), sub);
    assert_eq!(retrieve::root_for(&gp), Some(sub));

    #[cfg(unix)]
    {
        // Relative symlink inside ceiling targeting outside must also be rejected.
        let link_escape = proj.join("link_escape");
        std::os::unix::fs::symlink(&outside, &link_escape).unwrap();
        fs::write(out.join(".graphicle_root"), "link_escape").unwrap();
        assert_eq!(sections::section_root(&gp), proj);
        assert_eq!(retrieve::root_for(&gp), Some(proj.clone()));
        let _ = fs::remove_file(&link_escape);
    }

    // Escaping ceiling, UNC path, and oversized markers fall back to proj.
    for bad in [
        outside.display().to_string(),
        format!("{}/../outside", proj.display()),
        "//attacker-host/share/proj".to_string(),
        "x".repeat(4097),
    ] {
        fs::write(out.join(".graphicle_root"), &bad).unwrap();
        assert_eq!(sections::section_root(&gp), proj, "bad marker: {bad}");
        assert_eq!(
            retrieve::root_for(&gp),
            Some(proj.clone()),
            "bad marker: {bad}"
        );
    }
    let _ = fs::remove_file(out.join(".graphicle_root"));

    // retrieve::retrieve confines source reads and redacts secrets.
    fs::write(outside.join("secret.py"), "TOP_SECRET = 'leaked'\n").unwrap();
    fs::write(proj.join(".env"), "AWS_KEY=AKIAIOSFODNN7EXAMPLE123\n").unwrap();
    fs::write(
        proj.join("auth.py"),
        "def token():\n    return 'ghp_123456789012345678901234567890123456'\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.py"), proj.join("linked.py")).unwrap();

    let g = minimal_graph(vec![
        json!({"id": "n1", "label": "token", "source_file": "auth.py", "source_location": "L1"}),
        json!({"id": "n2", "label": "escape_token", "source_file": "../outside/secret.py", "source_location": "L1"}),
        json!({"id": "n3", "label": "abs_token", "source_file": outside.join("secret.py"), "source_location": "L1"}),
        json!({"id": "n4", "label": "unc_token", "source_file": "//host/share/secret.py", "source_location": "L1"}),
        json!({"id": "n5", "label": "env_token", "source_file": ".env", "source_location": "L1"}),
        json!({"id": "n6", "label": "link_token", "source_file": "linked.py", "source_location": "L1"}),
    ]);
    let index = SearchIndex::new(&g);
    let evidence = retrieve::retrieve(
        &g,
        &index,
        "token",
        &retrieve::Options {
            budget: 4000,
            snippet_lines: 10,
            root: Some(proj.clone()),
            include_tests: true,
        },
    );
    let auth = evidence.iter().find(|e| e.file == "auth.py").unwrap();
    let snippet = auth.snippet.as_deref().unwrap();
    assert!(
        !snippet.contains("ghp_"),
        "secret was not redacted: {snippet}"
    );
    assert!(
        snippet.contains("[redacted]"),
        "missing redaction marker: {snippet}"
    );

    for forbidden in [
        "../outside/secret.py",
        "//host/share/secret.py",
        ".env",
        "linked.py",
    ] {
        if let Some(item) = evidence.iter().find(|e| e.file == forbidden) {
            assert!(
                item.snippet.is_none(),
                "forbidden source {forbidden} leaked snippet: {:?}",
                item.snippet
            );
        }
    }

    // reflect::resolve_source_path confines source resolution inside section_root.
    assert_eq!(
        reflect::resolve_source_path("auth.py", &gp),
        Some(proj.join("auth.py"))
    );
    assert_eq!(
        reflect::resolve_source_path(&proj.join("auth.py").to_string_lossy(), &gp),
        Some(proj.join("auth.py"))
    );
    assert_eq!(
        reflect::resolve_source_path(&outside.join("secret.py").to_string_lossy(), &gp),
        None
    );
    assert_eq!(
        reflect::resolve_source_path(&proj.join(".env").to_string_lossy(), &gp),
        None
    );
    assert_eq!(
        reflect::resolve_source_path("../outside/secret.py", &gp),
        None
    );
    assert_eq!(reflect::resolve_source_path(".env", &gp), None);
    assert_eq!(
        reflect::resolve_source_path("//host/share/secret.py", &gp),
        None
    );
    #[cfg(unix)]
    assert_eq!(reflect::resolve_source_path("linked.py", &gp), None);
}

#[test]
fn finding_2_ignore_caps_and_fifo_refusal() {
    assert_eq!(detect::EncodingWarnings::default().max_bytes, None);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Over-1-MiB .gitignore is refused / fails without OOM.
    let big_ignore = vec![b'a'; (1 << 20) + 64];
    fs::write(root.join(".gitignore"), big_ignore).unwrap();
    let mut warnings = detect::EncodingWarnings::default();
    assert!(detect::IgnoreState::new(&root, &[], true, &mut warnings).is_err());

    #[cfg(unix)]
    {
        let fifo = root.join("pipe.txt");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(path_guard::read_local(&fifo).is_err());
    }
}

#[test]
fn finding_3_manifest_drops_unc_share_keys() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("ok.py"), "x = 1\n").unwrap();
    let manifest_path = root.join("manifest.json");

    let mut files = Map::new();
    files.insert(
        "//evil-server/share/leak.py".into(),
        json!({"mtime": 1.0, "md5": "000"}),
    );
    files.insert(
        r"\\evil-server\share\leak2.py".into(),
        json!({"mtime": 1.0, "md5": "111"}),
    );
    files.insert(
        root.join("ok.py").to_string_lossy().to_string(),
        json!({"mtime": 1.0, "md5": "222"}),
    );
    detect::save_manifest(
        &files,
        &manifest_path,
        "code",
        &detect::ManifestOptions {
            root: Some(root.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let loaded = detect::load_manifest(&manifest_path, Some(&root));
    let obj = loaded.as_object().unwrap();
    assert!(!obj.contains_key("//evil-server/share/leak.py"));
    assert!(!obj.contains_key(r"\\evil-server\share\leak2.py"));
}

#[cfg(unix)]
#[test]
fn finding_6_write_output_text_refuses_symlink_directory() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let outside = top.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let linked_out = top.join("linked_out");
    std::os::unix::fs::symlink(&outside, &linked_out).unwrap();

    // Real-directory chain checks used for subdirectories below `.graphicle`
    // refuse symlinked directories and `missing/..` traversal, while preserving
    // user-linked `.graphicle` / `--dir` compatibility tested in `output_folder_links`.
    let target = linked_out.join("GRAPH_REPORT.md");
    assert!(paths::ensure_real_dir(&linked_out).is_err());
    assert!(paths::verify_real_parent_chain(&target).is_err());
    assert!(!outside.join("GRAPH_REPORT.md").exists());

    // Traversal past a non-existent segment (`missing/..`) onto a symlinked dir must be refused too.
    let traversal = top.join("missing/../linked_out/pwned.txt");
    assert!(paths::ensure_real_dir(traversal.parent().unwrap()).is_err());
    assert!(paths::verify_real_parent_chain(&traversal).is_err());
    assert!(!outside.join("pwned.txt").exists());
}

#[cfg(unix)]
#[test]
fn finding_7_wiki_obsidian_and_canvas_refuse_symlinks_and_manifest_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let outside = top.join("outside");
    fs::create_dir_all(&outside).unwrap();

    let g = minimal_graph(vec![json!({
        "id": "a",
        "label": "Alpha",
        "source_file": "a.py",
        "file_type": "code",
        "confidence": "EXTRACTED"
    })]);
    let raw_comms = json!({"0": ["a"]});
    let labels: Map<String, Value> = node_attrs(&[("0", json!("Core"))]);
    let cohesion: Map<String, Value> = node_attrs(&[("0", json!(1.0))]);

    // Symlinked wiki out directory is refused.
    let wiki_link = top.join("wiki_link");
    std::os::unix::fs::symlink(&outside, &wiki_link).unwrap();
    assert!(wiki::to_wiki(&g, &raw_comms, &wiki_link, &labels, &cohesion, &[]).is_err());

    // Symlinked .md inside real wiki dir is never overwritten or deleted during orphan sweep.
    let real_wiki = top.join("wiki_real");
    fs::create_dir_all(&real_wiki).unwrap();
    let victim = outside.join("victim.md");
    fs::write(&victim, "keep-me").unwrap();
    std::os::unix::fs::symlink(&victim, real_wiki.join("stale.md")).unwrap();
    wiki::to_wiki(&g, &raw_comms, &real_wiki, &labels, &cohesion, &[]).unwrap();
    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-me");
    assert!(fs::symlink_metadata(real_wiki.join("stale.md")).is_ok());

    // A symlinked obsidian dir is refused; behind a symlinked .obsidian subdir nothing is written.
    let comms: cluster::Communities = vec![(0, vec![json!("a")])];
    let opts = export::VaultOptions::default();
    let mut diag = Diagnostics::default();
    let obs_link = top.join("obs_link");
    std::os::unix::fs::symlink(&outside, &obs_link).unwrap();
    assert!(export::to_obsidian(&g, &comms, &obs_link, &opts, &mut diag).is_err());

    let obs_real = top.join("obs_real");
    fs::create_dir_all(&obs_real).unwrap();
    std::os::unix::fs::symlink(&outside, obs_real.join(".obsidian")).unwrap();
    export::to_obsidian(&g, &comms, &obs_real, &opts, &mut diag).unwrap();
    assert!(!outside.join("graph.json").exists());

    // Poisoned manifest entry pointing outside vault must not delete outside files during pruning.
    let obs_clean = top.join("obs_clean");
    fs::create_dir_all(&obs_clean).unwrap();
    let escape_target = top.join("keep_outside.md");
    fs::write(&escape_target, "untouched").unwrap();
    fs::write(
        obs_clean.join(".graphicle_obsidian_manifest.json"),
        json!({"files": ["../keep_outside.md", "/abs/nope.md"]}).to_string(),
    )
    .unwrap();
    export::to_obsidian(&g, &comms, &obs_clean, &opts, &mut diag).unwrap();
    assert_eq!(fs::read_to_string(&escape_target).unwrap(), "untouched");

    // Canvas export refuses symlinked parent directory.
    let canvas_labels = BTreeMap::from([(0i64, json!("Core"))]);
    assert!(
        export::to_canvas(
            &g,
            &comms,
            &wiki_link.join("graph.canvas"),
            &canvas_labels,
            None,
            None,
        )
        .is_err()
    );
}

#[test]
fn finding_8_server_select_refuses_another_machine() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let proj_a = top.join("proj_a");
    let proj_b = top.join("proj_b");
    let proj_c = top.join("proj_c");
    for p in [&proj_a, &proj_b, &proj_c] {
        let out = p.join(".graphicle");
        fs::create_dir_all(&out).unwrap();
        fs::write(
            out.join("graph.json"),
            r#"{"directed":true,"multigraph":false,"nodes":[],"links":[]}"#,
        )
        .unwrap();
    }

    let server = serve::Server::new(&proj_a.join(".graphicle/graph.json"))
        .with_allowed_projects(vec![proj_b.clone()]);
    assert!(server.select(None).is_ok());
    assert!(server.select(proj_a.to_str()).is_ok());
    assert!(server.select(proj_b.to_str()).is_ok());
    assert!(server.select(proj_c.to_str()).is_ok());
    assert!(server.select(Some("//attacker-host/share/proj")).is_err());
}

#[test]
fn finding_9_xml_entity_expansion_and_pom_placeholders_are_bounded() {
    // Cumulative DTD Billion Laughs inside XmlDepth is refused.
    let xml_bomb = concat!(
        "<!DOCTYPE root [\n",
        "  <!ENTITY a \"aaaaaaaaaa\">\n",
        "  <!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">\n",
        "  <!ENTITY c \"&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;\">\n",
        "  <!ENTITY d \"&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;\">\n",
        "  <!ENTITY e \"&d;&d;&d;&d;&d;&d;&d;&d;&d;&d;\">\n",
        "  <!ENTITY f \"&e;&e;&e;&e;&e;&e;&e;&e;&e;&e;\">\n",
        "  <!ENTITY g \"&f;&f;&f;&f;&f;&f;&f;&f;&f;&f;\">\n",
        "]><root>&g;</root>"
    );
    assert!(extractors::base::xml_within_depth(xml_bomb).is_err());

    // Cumulative DTD Billion Laughs inside an opening-tag attribute is also refused.
    let attr_xml_bomb = concat!(
        "<!DOCTYPE root [\n",
        "  <!ENTITY a \"aaaaaaaaaa\">\n",
        "  <!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">\n",
        "  <!ENTITY c \"&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;\">\n",
        "  <!ENTITY d \"&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;\">\n",
        "  <!ENTITY e \"&d;&d;&d;&d;&d;&d;&d;&d;&d;&d;\">\n",
        "  <!ENTITY f \"&e;&e;&e;&e;&e;&e;&e;&e;&e;&e;\">\n",
        "  <!ENTITY g \"&f;&f;&f;&f;&f;&f;&f;&f;&f;&f;\">\n",
        "]><project attr=\"&g;\"/>"
    );
    assert!(extractors::base::xml_within_depth(attr_xml_bomb).is_err());

    // Small legitimate DTD entity still passes.
    let benign_xml =
        "<!DOCTYPE p [<!ENTITY ver \"1.0\">]><project><version>&ver;</version></project>";
    assert!(extractors::base::xml_within_depth(benign_xml).is_ok());

    // Oversized POM properties / recursive placeholder expansion stays bounded.
    let long_prop = "a".repeat(600);
    let expanded_chain = "${p1}".repeat(20);
    let pom = format!(
        r#"<project>
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>demo</artifactId>
            <version>1.0</version>
            <properties>
                <p1>{}</p1>
                <big>{}</big>
            </properties>
            <dependencies>
                <dependency>
                    <groupId>org.example</groupId>
                    <artifactId>{}</artifactId>
                    <version>1.0</version>
                </dependency>
                <dependency>
                    <groupId>org.example</groupId>
                    <artifactId>${{big}}</artifactId>
                    <version>1.0</version>
                </dependency>
                <dependency>
                    <groupId>org.example</groupId>
                    <artifactId>ok-lib</artifactId>
                    <version>${{p1}}</version>
                </dependency>
            </dependencies>
        </project>"#,
        "x".repeat(40),
        long_prop,
        expanded_chain
    );
    let parsed = manifest_ingest::parse_pom(&pom).unwrap();
    assert_eq!(parsed["name"], json!("com.example:demo"));
    assert_eq!(parsed["version"], json!("1.0"));
    let deps = parsed["deps"].as_array().unwrap();
    // >512-byte expanded `${p1}`*20 dependency is omitted, `${big}` does not expand
    // (because `<big>` >512 bytes was skipped), and `ok-lib` remains present.
    assert!(deps.iter().all(|d| d.as_str().unwrap().len() <= 512));
    assert!(
        deps.iter()
            .any(|d| d.as_str() == Some("org.example:ok-lib"))
    );
    assert!(
        !deps
            .iter()
            .any(|d| d.as_str().unwrap().contains(&long_prop))
    );
}

#[test]
fn finding_11_frontmatter_handles_yaml_alias_bomb_without_hang() {
    let mut lines = vec!["a0: &a0 [x, x]".to_string()];
    for i in 1..=16 {
        lines.push(format!("a{i}: &a{i} [*a{}, *a{}]", i - 1, i - 1));
    }
    lines.push("title: test".to_string());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let fm = extractors::markdown::parse_frontmatter(&refs);
    assert_eq!(fm["title"], json!("test"));
}
