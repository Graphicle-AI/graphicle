use graphicle::detect::{DetectOptions, Detector, DocumentLimits, docx_to_markdown, is_sensitive};
use graphicle::extract_languages::{normalize_cpp_cli, normalize_cpp_export_macros};
use graphicle::extractors::{
    apex::extract_apex,
    base::parse_with_timeout_micros,
    dart::extract_dart,
    fortran::strip_include_directives,
    markdown::{enter_scan_root, resolve_markdown_link},
    pascal_paths, precise_dart,
    resolution_types::go_import_path_for_file,
    rst,
    sln::extract_sln,
    sql::extract_sql,
};
use graphicle::graph::Graph;
use graphicle::{cache_api, cluster, manifest_ingest, par, rcfile, watch};
use serde_json::{Map, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

#[test]
fn manifest_pom_disables_dtd_and_entity_expansion() {
    let dtd_pom = r#"<?xml version="1.0"?>
<!DOCTYPE project [
  <!ENTITY secret SYSTEM "file:///etc/passwd">
]>
<project><artifactId>&secret;</artifactId></project>"#;
    assert!(manifest_ingest::parse_pom(dtd_pom).is_err());

    let normal = r#"<project><groupId>org.example</groupId><artifactId>demo</artifactId><version>1.0</version></project>"#;
    let parsed = manifest_ingest::parse_pom(normal).unwrap();
    assert_eq!(parsed["name"], "org.example:demo");
}

#[test]
fn parser_timeout_micros_cancels_or_bounds_parse() {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_json::LANGUAGE.into())
        .unwrap();
    assert!(parse_with_timeout_micros(&mut parser, br#"{"ok": [1, 2, 3]}"#, 5_000_000).is_some());
    let huge = format!("[{}0]", "1,".repeat(50_000));
    let start = std::time::Instant::now();
    let _ = parse_with_timeout_micros(&mut parser, huge.as_bytes(), 1);
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn replaced_fancy_regex_extractors_scale_linearly() {
    let dir = tempfile::tempdir().unwrap();

    // extract_languages C++/CLI + export macros with pathological repeated tokens
    let cpp_cli_input = format!("public ref class {}Foo^ : Bar {{}};", "   ".repeat(2000));
    let _ = normalize_cpp_cli(cpp_cli_input.as_bytes());
    let export_input = format!("class {} final : Base {{}};", "MOD_API ".repeat(500));
    let normalized = normalize_cpp_export_macros(export_input.as_bytes());
    assert_eq!(normalized.len(), export_input.len());

    // apex
    let apex_path = dir.path().join("Many.cls");
    let annotations = "@AuraEnabled(cacheable=true)\n".repeat(100);
    std::fs::write(
        &apex_path,
        format!("{annotations}public class Many {{\n    public void run() {{}}\n}}\n"),
    )
    .unwrap();
    let apex = extract_apex(&apex_path).unwrap();
    assert!(
        apex["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"] == "Many")
    );

    // dart legacy typedef linear scan
    let dart_path = dir.path().join("types.dart");
    std::fs::write(
        &dart_path,
        format!(
            "typedef int Function(int) Make(int x);\n{}",
            "typedef Foo = Bar;\n".repeat(200)
        ),
    )
    .unwrap();
    let dart = extract_dart(&dart_path).unwrap();
    assert!(
        dart["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"] == "Make")
    );

    // sql recovery + packages without fancy_regex
    let sql_path = dir.path().join("pkg.sql");
    std::fs::write(
        &sql_path,
        "CREATE OR REPLACE PACKAGE body IS\n  PROCEDURE p IS BEGIN INSERT INTO target_tbl VALUES (1); END p;\nEND body;\n",
    )
    .unwrap();
    let sql = extract_sql(&sql_path, None).unwrap();
    assert!(sql["nodes"].as_array().unwrap().len() >= 2);
}

#[test]
fn fortran_strip_include_handles_splices_digraphs_and_trigraphs() {
    let raw = b"#in\\\nclude \"/etc/passwd\"\n%:include \"secret.h\"\n??=include \"other.h\"\ninteger :: x = 1\n";
    let stripped = strip_include_directives(raw);
    let text = String::from_utf8_lossy(&stripped);
    assert!(!text.contains("/etc/passwd"));
    assert!(!text.contains("secret.h"));
    assert!(!text.contains("other.h"));
    assert!(text.contains("integer :: x = 1"));
    assert_eq!(
        stripped.iter().filter(|b| **b == b'\n').count(),
        raw.iter().filter(|b| **b == b'\n').count()
    );
}

#[test]
fn sln_markdown_go_dart_pascal_confine_to_root() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    std::fs::write(outside.join("pubspec.yaml"), "name: escaped_pkg\n").unwrap();
    std::fs::write(outside.join("go.mod"), "module example.com/escaped\n").unwrap();
    std::fs::write(
        outside.join("conf.py"),
        "source_suffix = ['.txt', '.rst']\n",
    )
    .unwrap();

    // precise_dart off-by-one fix: root has no pubspec.yaml; must not climb into dir.path()/outside
    let dart_file = repo.join("sub/a.dart");
    std::fs::write(&dart_file, "import 'package:escaped_pkg/x.dart';\n").unwrap();
    let mut nodes = vec![json!({
        "id": "sub_a_dart",
        "label": "a.dart",
        "source_file": "sub/a.dart",
    })];
    let mut edges = vec![];
    precise_dart::resolve(&mut nodes, &mut edges, &[], &repo);
    assert!(edges.is_empty());

    // resolution_types GoModules root confinement
    assert_eq!(
        go_import_path_for_file(Path::new("sub/main.go"), &repo),
        None
    );

    // sln project traversal confinement
    let sln_path = repo.join("App.sln");
    std::fs::write(
        &sln_path,
        "Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Escape\", \"../outside/Escape.csproj\", \"{11111111-1111-1111-1111-111111111111}\"\nEndProject\n",
    )
    .unwrap();
    let sln = extract_sln(&sln_path);
    assert!(!sln.to_string().contains("Escape.csproj"));

    // markdown link confinement inside active scan root
    let _scan = enter_scan_root(Some(&repo));
    assert_eq!(
        resolve_markdown_link("../../outside/secret.md", &repo.join("sub"), false).unwrap(),
        None
    );

    // rst sphinx conf.py confinement
    assert!(!rst::is_sphinx_txt(&repo.join("sub/notes.txt")));

    // pascal_paths root confinement
    let pas_file = repo.join("sub/Unit1.pas");
    std::fs::write(&pas_file, "unit Unit1; interface implementation end.").unwrap();
    assert!(pascal_paths::project_root(&pas_file).starts_with(&repo));
}

#[cfg(unix)]
#[test]
fn extractors_refuse_leaf_symlinks_with_open_local() {
    use graphicle::extractors::{
        dm::extract_dmi, json_config::extract_json, pascal_forms::extract_delphi_form,
        robot::extract_robot, yaml_config::extract_yaml,
    };
    type SymlinkCheck<'a> = (&'a str, &'a Path, fn(&Path) -> bool);
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("secret.txt");
    std::fs::write(&secret, "secret content\n").unwrap();
    let secret_json = dir.path().join("secret.json");
    std::fs::write(&secret_json, "{\"name\": \"secret\"}\n").unwrap();

    let checks: &[SymlinkCheck<'_>] = &[
        ("link.dmi", &secret, |p| {
            extract_dmi(p).is_ok_and(|v| v.get("error").is_some())
        }),
        ("link.dfm", &secret, |p| {
            extract_delphi_form(p).get("error").is_some()
        }),
        ("link.yaml", &secret, |p| {
            extract_yaml(p).get("error").is_some()
        }),
        ("link.json", &secret_json, |p| {
            extract_json(p).get("error").is_some()
        }),
        ("link.robot", &secret, |p| {
            extract_robot(p).get("error").is_some()
        }),
    ];
    for (name, target, check) in checks.iter().copied() {
        let link = dir.path().join(name);
        std::os::unix::fs::symlink(target, &link).unwrap();
        assert!(check(&link), "{name} should refuse symlink");
    }
}

#[test]
fn detect_sensitive_env_and_rc_override_bypass_and_docx_bounds() {
    let dir = tempfile::tempdir().unwrap();
    // Non-leading-dot .env files must be flagged as sensitive
    assert!(is_sensitive(&dir.path().join("prod.env")));
    assert!(is_sensitive(&dir.path().join("app.env.local")));
    assert!(!is_sensitive(&dir.path().join(".env.example")));

    // .graphiclerc override cannot make a secret-named extension exempt
    struct ResetRc;
    impl Drop for ResetRc {
        fn drop(&mut self) {
            rcfile::set_language_overrides(None);
        }
    }
    let _reset = ResetRc;
    let overrides = BTreeMap::from([(".custom".to_string(), ".py".to_string())]);
    rcfile::set_language_overrides(Some(&overrides));
    assert!(is_sensitive(&dir.path().join("credentials/api.custom")));
    assert!(is_sensitive(&dir.path().join("secret_token.custom")));
    drop(_reset);

    // Crafted DOCX with excessive w:gridBefore must fail safely (empty output)
    let docx_path = dir.path().join("evil.docx");
    let file = std::fs::File::create(&docx_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tr>
        <w:trPr><w:gridBefore w:val="9999999"/></w:trPr>
        <w:tc><w:p><w:r><w:t>x</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#,
    )
    .unwrap();
    zip.finish().unwrap();
    assert_eq!(docx_to_markdown(&docx_path, DocumentLimits::default()), "");

    // Compressed DOCX with repeated empty gridSpan=16384 rows must stop at structural cap
    let empty_bomb_path = dir.path().join("empty_grid_bomb.docx");
    let file = std::fs::File::create(&empty_bomb_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", opts).unwrap();
    let rows =
        "<w:tr><w:tc><w:tcPr><w:gridSpan w:val=\"16384\"/></w:tcPr><w:p/></w:tc></w:tr>".repeat(40);
    zip.write_all(
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:tbl>{rows}</w:tbl></w:body>
</w:document>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap();
    let tight = DocumentLimits {
        raw_bytes: 1_000_000,
        decompressed_bytes: 200_000,
        compression_ratio: 500,
    };
    assert_eq!(docx_to_markdown(&empty_bomb_path, tight), "");

    // Compressed DOCX with repeated empty gridBefore=16384 rows must also stop at structural cap
    let before_bomb_path = dir.path().join("empty_before_bomb.docx");
    let file = std::fs::File::create(&before_bomb_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file("word/document.xml", opts).unwrap();
    let before_rows = "<w:tr><w:trPr><w:gridBefore w:val=\"16384\"/></w:trPr></w:tr>".repeat(40);
    zip.write_all(
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:tbl>{before_rows}</w:tbl></w:body>
</w:document>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap();
    assert_eq!(docx_to_markdown(&before_bomb_path, tight), "");

    // Deeply nested directory walk stops cleanly at depth bound without stack overflow
    let mut deep = dir.path().join("tree");
    for _ in 0..270 {
        deep.push("a");
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("leaf.py"), "x = 1\n").unwrap();
    std::fs::write(dir.path().join("top.py"), "x = 1\n").unwrap();
    let detected = Detector::default()
        .detect(
            dir.path(),
            &DetectOptions {
                gitignore: false,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        detected["files"]["code"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap_or("").ends_with("top.py"))
    );
}

#[test]
fn rcfile_bounds_size_and_query_budget_and_preserves_small_values() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".graphiclerc"), "query_budget=50\n").unwrap();
    let cfg = rcfile::load_rc_file(dir.path()).unwrap();
    assert_eq!(cfg.query_budget, Some(50));

    std::fs::write(dir.path().join(".graphiclerc"), "query_budget=999999999\n").unwrap();
    let cfg = rcfile::load_rc_file(dir.path()).unwrap();
    assert_eq!(cfg.query_budget, Some(100_000));

    std::fs::write(dir.path().join(".graphiclerc"), vec![b'#'; 70 * 1024]).unwrap();
    assert!(rcfile::load_rc_file(dir.path()).is_err());
}

#[test]
fn watch_lock_and_partner_graphs_and_scip_root_confinement() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    std::fs::create_dir_all(&out).unwrap();
    let lock = watch::RebuildLock::acquire(&out, false).unwrap().unwrap();
    assert!(watch::RebuildLock::acquire(&out, false).unwrap().is_none());
    drop(lock);
    assert!(!out.join(".rebuild.lock").exists());

    assert_eq!(
        watch::report_for_compare("# Graph\n- Built from commit: `abc123`\nBody\n"),
        "# Graph\nBody\n"
    );

    // Transitive deleted_import_partners
    let a = dir.path().join("a.py");
    let b = dir.path().join("b.py");
    let c = dir.path().join("c.py");
    std::fs::write(&b, "import a\n").unwrap();
    std::fs::write(&c, "import b\n").unwrap();
    let id_fn = |p: &str| {
        Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
    };
    let nodes = vec![
        json!({"id": "n_a", "source_file": a.to_string_lossy()}),
        json!({"id": "n_b", "source_file": b.to_string_lossy()}),
        json!({"id": "n_c", "source_file": c.to_string_lossy()}),
    ];
    let edges = vec![
        json!({"source": "n_b", "target": "n_a", "relation": "imports", "source_file": b.to_string_lossy()}),
        json!({"source": "n_c", "target": "n_b", "relation": "imports", "source_file": c.to_string_lossy()}),
    ];
    let deleted = BTreeSet::from(["a.py".to_string()]);
    let partners = watch::deleted_import_partners(
        &[],
        &deleted,
        &[b.clone(), c.clone()],
        &nodes,
        &edges,
        &id_fn,
        &|_| false,
    );
    assert_eq!(partners.len(), 2);

    // added_import_partners placeholder token boundary check
    let d = dir.path().join("api.py");
    std::fs::write(&d, "def ping(): pass\n").unwrap();
    let added = watch::added_import_partners(
        &[d],
        std::slice::from_ref(&b),
        &[
            json!({"id": "n_b", "source_file": b.to_string_lossy()}),
            json!({"id": "ref_api"}),
        ],
        &[
            json!({"source": "n_b", "target": "ref_api", "relation": "imports", "source_file": b.to_string_lossy(), "_origin": "ast"}),
        ],
        &id_fn,
        &|_| false,
    );
    assert_eq!(added.len(), 1);

    // SCIP root index symlink escape refusal
    #[cfg(unix)]
    {
        use graphicle::extractors::precise_scip;
        let outside = dir.path().join("outside.scip");
        std::fs::write(&outside, b"").unwrap();
        let repo = dir.path().join("scip_repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("index.scip")).unwrap();
        let found = precise_scip::index_paths(&repo);
        assert!(!found.contains(&repo.join("index.scip")));
    }
}

#[test]
fn par_pool_reaper_and_cluster_modularity_and_cache_api() {
    // Reusable worker pool & single reaper
    let mapped = par::map(&(0..200).collect::<Vec<u64>>(), 4, |n| n * 2);
    assert_eq!(mapped[42], 84);
    let parts = par::pool(2, par::on_parse_stack);
    assert!(parts.iter().all(|&b| b));
    par::drop_later(vec![1u8; 4096]);

    // Cluster weighted graph / modularity on disconnected components
    let mut g = Graph::new(false, false);
    for i in 0..8 {
        let mut attrs = Map::new();
        attrs.insert("label".into(), json!(format!("n{i}")));
        g.add_node(json!(format!("n{i}")), attrs).unwrap();
    }
    for (u, v) in [
        ("n0", "n1"),
        ("n1", "n2"),
        ("n2", "n0"),
        ("n4", "n5"),
        ("n5", "n6"),
        ("n6", "n4"),
    ] {
        let mut attrs = graphicle::record::Attributes::new();
        attrs.insert("weight".into(), json!(1.0));
        g.add_edge(json!(u), json!(v), None, attrs).unwrap();
    }
    let comms = cluster::cluster(&g, 1.0, None, "louvain").unwrap();
    assert!(!comms.is_empty());
    let scores = cluster::score_all(&g, &comms);
    assert!(scores.as_object().is_some_and(|o| !o.is_empty()));
    let _ = cluster::cohesion_score(&g, &comms[0].1);

    // cache_api without "state" omits full state serialization
    let resp = cache_api::dispatch(&json!({"function": "clear_all", "arguments": {}})).unwrap();
    assert!(resp.get("state").is_none());
}

#[cfg(feature = "precise-js")]
#[test]
fn precise_js_handles_export_star_cycles_without_exponential_blowup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = root.join("a.ts");
    let b = root.join("b.ts");
    let entry = root.join("entry.ts");
    std::fs::write(
        &a,
        "export * from './b';\nexport function target() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(&b, "export * from './a';\n").unwrap();
    std::fs::write(
        &entry,
        "import { missing } from './a';\nexport function caller() { missing(); }\n",
    )
    .unwrap();
    let nodes = vec![
        json!({"id": "entry_caller", "label": "caller()", "source_file": "entry.ts", "source_location": "L2"}),
        json!({"id": "a_target", "label": "target()", "source_file": "a.ts", "source_location": "L2"}),
    ];
    let mut edges = vec![];
    graphicle::extractors::precise_js::resolve(&[entry, a, b], &nodes, &mut edges, &[], &[], root);
    assert!(edges.is_empty());

    // 15-layer diamond DAG with a cycle back-edge (L14 -> L0) must terminate quickly
    let dag_dir = dir.path().join("diamond_cycle");
    std::fs::create_dir_all(&dag_dir).unwrap();
    let mut dag_files = Vec::new();
    for i in 0..15usize {
        let p_a = dag_dir.join(format!("l{i}_a.ts"));
        let p_b = dag_dir.join(format!("l{i}_b.ts"));
        let body = if i < 14 {
            let next = i + 1;
            format!("export * from './l{next}_a';\nexport * from './l{next}_b';\n")
        } else {
            "export * from './l0_a';\nexport * from './l0_b';\n".to_string()
        };
        std::fs::write(&p_a, &body).unwrap();
        std::fs::write(&p_b, &body).unwrap();
        dag_files.push(p_a);
        dag_files.push(p_b);
    }
    let caller_file = dag_dir.join("entry.ts");
    std::fs::write(
        &caller_file,
        "import { never_found } from './l0_a';\nexport function driver() { never_found(); }\n",
    )
    .unwrap();
    dag_files.push(caller_file);
    let dag_nodes = vec![
        json!({"id": "driver", "label": "driver()", "source_file": "entry.ts", "source_location": "L2"}),
    ];
    let mut dag_edges = vec![];
    let started = std::time::Instant::now();
    graphicle::extractors::precise_js::resolve(
        &dag_files,
        &dag_nodes,
        &mut dag_edges,
        &[],
        &[],
        &dag_dir,
    );
    assert!(dag_edges.is_empty());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
