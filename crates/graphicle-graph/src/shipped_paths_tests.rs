//! What an output folder that comes with a repository can name: paths on
//! another machine, links, file names, and numbers in documents. On Unix a
//! path that begins with `//` stands for another machine: it is the local
//! path without the first slash, so a look at it would succeed and shows.
#![cfg(unix)]
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

struct Project {
    _temp: tempfile::TempDir,
    root: PathBuf,
    out: PathBuf,
    elsewhere: PathBuf,
}
impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(temp.path()).unwrap();
        let (root, elsewhere) = (base.join("repo"), base.join("elsewhere"));
        let out = root.join(".graphicle");
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("a.py"), "x = 1\n").unwrap();
        fs::write(root.join("b.py"), "y = 2\n").unwrap();
        Self {
            _temp: temp,
            root,
            out,
            elsewhere,
        }
    }
    fn write(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.out.join(name);
        fs::write(&path, value.to_string()).unwrap();
        path
    }
    fn graph(&self, source: &str) -> PathBuf {
        self.write(
            "graph.json",
            &json!({"nodes":[{"id":"a","label":"a","file_type":"code","source_file":source}],
                "links":[]}),
        )
    }
}
/// `path` as a path on another machine.
fn remote(path: &Path) -> String {
    format!("/{}", path.display())
}
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn manifest_rows_on_another_machine_are_dropped() {
    let p = Project::new();
    let row = json!({"mtime":0,"ast_hash":"x","semantic_hash":""});
    let away = remote(&p.elsewhere.join("a.py"));
    symlink(remote(&p.elsewhere), p.root.join("linked")).unwrap();
    let manifest = p.write(
        "manifest.json",
        &json!({away.clone(): row, "linked/a.py": row, "b.py": row}),
    );
    let loaded = crate::detect::load_manifest(&manifest, Some(&p.root));
    assert!(loaded.get(&away).is_none(), "{loaded}");
    let full = json!({"files":{"code":[text(&p.root.join("b.py"))]},"total_files":1});
    let split =
        crate::detect_manifest::incremental_from_full(full, &loaded, "ast", Some(&p.root)).unwrap();
    for list in ["deleted_files", "excluded_files"] {
        assert!(!split[list].to_string().contains("//"), "{split}");
    }
    // The file behind the link counts as gone, not as one left out.
    assert_eq!(split["excluded_files"], json!([]), "{split}");
    let mut files = Map::new();
    files.insert("code".into(), json!([text(&p.root.join("b.py"))]));
    crate::detect::save_manifest(
        &files,
        &manifest,
        "ast",
        &crate::detect::ManifestOptions {
            root: Some(p.root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let written: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let keys = written.as_object().unwrap().keys().collect::<Vec<_>>();
    assert_eq!(keys, ["b.py"]);
}

#[test]
fn a_recorded_root_on_another_machine_is_not_taken() {
    let p = Project::new();
    let graph = p.graph("b.py");
    let marker = p.out.join(".graphicle_root");
    fs::write(&marker, remote(&p.elsewhere)).unwrap();
    assert_eq!(crate::cli_commands::graph_root_for(&graph), p.root);
    assert_eq!(
        crate::build_normalize::infer_merge_root(&graph, ".graphicle"),
        Some(p.root.clone())
    );
    // Inside the project, but spelled as another machine: not made canonical.
    fs::create_dir(p.root.join("sub")).unwrap();
    fs::write(&marker, remote(&p.root.join("sub"))).unwrap();
    let (root, warning) = crate::hooks_runtime::saved_root(&p.root, &p.out);
    assert_eq!(root, p.root);
    assert!(warning.is_some());
    // Nor through a link in the project.
    symlink(remote(&p.root.join("sub")), p.root.join("linked")).unwrap();
    fs::write(&marker, "linked").unwrap();
    assert_eq!(crate::hooks_runtime::saved_root(&p.root, &p.out).0, p.root);
    // An out-of-repo folder is confined back to the project root, while an
    // in-repo subfolder goes on working.
    fs::write(&marker, text(&p.elsewhere)).unwrap();
    assert_eq!(crate::cli_commands::graph_root_for(&graph), p.root);
    fs::write(&marker, "sub").unwrap();
    assert_eq!(
        crate::hooks_runtime::saved_root(&p.root, &p.out),
        (p.root.join("sub"), None)
    );
}

#[test]
fn learning_sources_on_another_machine_are_stale() {
    let p = Project::new();
    let graph = p.graph("b.py");
    let file = p.elsewhere.join("a.py");
    let in_repo = p.root.join("b.py");
    let entry_for = |source: String, hashed: &Path| {
        p.write(
            crate::reflect::LEARNING_SIDECAR_NAME,
            &json!({"version":1,"nodes":{"a":{"status":"preferred","source_file":source,
                "code_fingerprint":crate::reflect::content_hash(hashed)}}}),
        );
        crate::reflect::load_learning_overlay(&graph).unwrap()["a"]["stale"].clone()
    };
    assert_eq!(entry_for("b.py".into(), &in_repo), false);
    assert_eq!(entry_for(text(&file), &file), true);
    assert_eq!(entry_for(remote(&file), &file), true);
    assert_eq!(
        crate::reflect::resolve_source_path(&remote(&file), &graph),
        None
    );
    fs::write(p.out.join(".graphicle_root"), remote(&p.elsewhere)).unwrap();
    assert_eq!(entry_for("a.py".into(), &file), true);
    fs::write(p.out.join(".graphicle_root"), text(&p.elsewhere)).unwrap();
    assert_eq!(entry_for("a.py".into(), &file), true);
    assert_eq!(entry_for("b.py".into(), &in_repo), false);
}

#[test]
fn stored_sources_on_another_machine_are_not_resolved() {
    let p = Project::new();
    // The path resolves to a file of the project: only a look could tell.
    let source = remote(&p.root.join("b.py"));
    let graph = p.graph(&source);
    let (stale, kept) =
        crate::cli_state::stale_sources(&graph, &p.root, &Default::default(), &json!({}));
    assert_eq!((stale, kept), (vec![], 0));
    let unchanged = [text(&p.root.join("b.py"))];
    assert_eq!(
        crate::cli_state::zero_sources(&graph, &p.root, &unchanged, false, None),
        unchanged
    );
    // Resolving the link would show the root's own file.
    symlink(&p.elsewhere, p.root.join("alias")).unwrap();
    let alias = remote(&p.root.join("alias/a.py"));
    assert_eq!(crate::build::norm_path(&alias, Some(&p.elsewhere)), alias);
    assert_eq!(
        crate::build_normalize::abs_identity(&json!(alias), Some(&p.root)).unwrap(),
        Some(alias.clone())
    );
    for value in [
        crate::cli_state::read_graph(&graph).unwrap(),
        crate::serve::load_graph(&graph)
            .unwrap()
            .to_node_link("links"),
        crate::affected::load_graph(&graph)
            .unwrap()
            .to_node_link("links"),
    ] {
        assert_eq!(value["nodes"][0]["source_file"], "", "{value}");
    }
}

#[test]
fn a_graph_file_linked_to_another_machine_is_not_read() {
    let p = Project::new();
    let real = p.graph("b.py");
    fs::rename(&real, p.elsewhere.join("graph.json")).unwrap();
    symlink(remote(&p.elsewhere.join("graph.json")), &real).unwrap();
    assert!(crate::serve::load_graph(&real).is_err());
    assert!(
        crate::serve::GraphContextCache::new(1)
            .load(&real, false)
            .is_err()
    );
    assert!(crate::cli::load(&real, None).is_err());
    let indexed = crate::cli::load_indexed(&real, None, None, crate::snapshot::Variant::Query);
    assert!(indexed.is_err());
    assert!(crate::cli_state::read_graph(&real).is_err());
    assert!(crate::affected::load_graph(&real).is_err());
    assert!(crate::prs::load_graph_json(&real, None).is_none());
    // A link to a graph on this computer goes on working.
    fs::remove_file(&real).unwrap();
    symlink(p.elsewhere.join("graph.json"), &real).unwrap();
    assert!(crate::serve::load_graph(&real).is_ok());
}

#[test]
fn a_report_that_is_a_link_is_not_served() {
    let p = Project::new();
    let graph = p.graph("b.py");
    let outside = p.elsewhere.join("outside.txt");
    fs::write(&outside, "[default]\nprecious = 1\n").unwrap();
    let report = p.out.join("GRAPH_REPORT.md");
    let read = || {
        crate::serve::Server::new(&graph)
            .resource("graphicle-graph://report")
            .unwrap()
    };
    symlink(&outside, &report).unwrap();
    assert!(!read().contains("precious"));
    fs::remove_file(&report).unwrap();
    // Graphicle's own report is, with what looks like a credential masked.
    let token = format!("ghp_{}", "a1B2".repeat(9));
    fs::write(&report, format!("# Report\nuses {token}\n")).unwrap();
    let text = read();
    assert!(text.starts_with("# Report\n"), "{text}");
    assert!(!text.contains(&token), "{text}");
    fs::write(&report, "x".repeat(10 * 1024 * 1024 + 1)).unwrap();
    assert!(read().len() < 200);
    // Nor a sidecar behind a link, nor a graph that is a device.
    symlink(
        "/dev/zero",
        p.out.join(crate::reflect::LEARNING_SIDECAR_NAME),
    )
    .unwrap();
    assert_eq!(
        crate::reflect::load_learning_overlay(&graph).unwrap(),
        json!({})
    );
    fs::remove_file(&graph).unwrap();
    symlink("/dev/zero", &graph).unwrap();
    assert!(crate::serve::load_graph(&graph).is_err());
}

#[test]
fn any_project_on_this_computer_is_served() {
    let p = Project::new();
    let graph = p.graph("b.py");
    let other = Project::new();
    let theirs = other.graph("b.py");
    let server = crate::serve::Server::new(&graph);
    let (path, _) = server.select(other.root.to_str()).unwrap();
    assert_eq!(path, theirs);
    assert_eq!(server.select(None).unwrap().0, graph);
}

#[test]
fn a_project_path_on_another_machine_is_refused() {
    let p = Project::new();
    p.graph("b.py");
    let server = crate::serve::Server::new(&p.out.join("graph.json"));
    assert!(server.select(Some(&text(&p.root))).is_ok());
    assert!(server.select(Some(&remote(&p.root))).is_err());
}

#[test]
fn a_source_an_answer_names_on_another_machine_is_out_of_scope() {
    let p = Project::new();
    let away = remote(&p.elsewhere.join("a.py"));
    assert_eq!(
        crate::llm::resolved_against_root(&away, &p.root),
        PathBuf::from(&away)
    );
    let mut merged = json!({"nodes":[
        {"id":"far","source_file":away},
        {"id":"inside","source_file":remote(&p.root.join("b.py"))},
        {"id":"near","source_file":"b.py"}
    ],"edges":[],"hyperedges":[]});
    let chunks = [vec![crate::file_slice::Unit::Path(p.root.join("b.py"))]];
    crate::llm_extract::reconcile(&mut merged, &chunks, &p.root, &mut Default::default());
    let ids = merged["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["near"], "{merged}");
}

#[test]
fn a_link_is_judged_by_the_file_it_leads_to() {
    let p = Project::new();
    fs::create_dir_all(p.root.join("docs")).unwrap();
    fs::create_dir_all(p.root.join("private")).unwrap();
    fs::create_dir_all(p.root.join(".git")).unwrap();
    for (name, content) in [
        (".env", "DB_PASSWORD=x\n"),
        (".gitignore", ".env\nprivate/\n"),
        ("private/plan.md", "# plan\n"),
        ("private/key.py", "K = 1\n"),
        (".git/config", "[remote]\n"),
        ("README.md", "# readme\n"),
    ] {
        fs::write(p.root.join(name), content).unwrap();
    }
    for (target, link) in [
        ("../.env", "docs/setup.md"),
        ("../.env", "docs/picture.png"),
        ("../.env", "docs/settings.py"),
        ("../private/plan.md", "docs/plan.md"),
        ("../private/key.py", "docs/key.py"),
        ("../.git/config", "docs/remote.md"),
        ("../README.md", "docs/index.md"),
        ("../b.py", "docs/same.py"),
        // Through a second link.
        ("setup.md", "docs/twice.md"),
    ] {
        symlink(target, p.root.join(link)).unwrap();
    }
    let hidden = [
        "setup.md",
        "picture.png",
        "settings.py",
        "plan.md",
        "key.py",
        "remote.md",
        "twice.md",
    ];
    let found = crate::detect::Detector::default()
        .detect(&p.root, &Default::default())
        .unwrap();
    for name in hidden {
        assert!(
            !found["files"].to_string().contains(name),
            "{name}: {found}"
        );
        assert!(
            found["skipped_sensitive"].to_string().contains(name),
            "{name}"
        );
    }
    for name in ["docs/index.md", "docs/same.py", "README.md"] {
        assert!(found["files"].to_string().contains(name), "{name}: {found}");
    }
    let collected = crate::extract::collect_files(&p.root, false, None).unwrap();
    let names = collected
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(names.contains(&"same.py".to_string()), "{names:?}");
    for name in ["settings.py", "key.py"] {
        assert!(!names.contains(&name.to_string()), "{names:?}");
    }
    // Nor is one sent to a model by a caller that lists it.
    let units = ["docs/setup.md", "docs/index.md"]
        .map(|name| crate::file_slice::Unit::Path(p.root.join(name)));
    let sent = crate::llm_source::read_files(
        &units,
        &p.root,
        &mut Default::default(),
        &mut Default::default(),
    );
    assert!(!sent.contains("DB_PASSWORD"), "{sent}");
    assert!(sent.contains("# readme"), "{sent}");
}

/// Where names are compared without regard to case (macOS, Windows), a link
/// that spells its target another way is judged by the name on disk.
#[test]
fn a_link_is_judged_by_the_name_on_disk() {
    let p = Project::new();
    fs::create_dir_all(p.root.join("private")).unwrap();
    fs::write(p.root.join("private/plan.md"), "# plan\n").unwrap();
    fs::write(p.root.join(".gitignore"), "private/\n").unwrap();
    symlink("PRIVATE/plan.md", p.root.join("notes.md")).unwrap();
    let found = crate::detect::Detector::default()
        .detect(&p.root, &Default::default())
        .unwrap();
    assert!(!found["files"].to_string().contains("notes.md"), "{found}");
}

/// Folders followed through links (`--follow-symlinks`) are judged the same.
#[test]
fn a_followed_folder_is_judged_by_where_it_lies() {
    let p = Project::new();
    fs::create_dir_all(p.root.join("private")).unwrap();
    fs::write(p.root.join("private/plan.md"), "# plan\n").unwrap();
    fs::write(p.root.join(".gitignore"), "private/\n").unwrap();
    symlink("private", p.root.join("public")).unwrap();
    let options = crate::detect::DetectOptions {
        follow_symlinks: Some(true),
        ..Default::default()
    };
    let found = crate::detect::Detector::default()
        .detect(&p.root, &options)
        .unwrap();
    assert!(!found["files"].to_string().contains("plan.md"), "{found}");
}

#[test]
fn old_cache_versions_are_not_cleared_through_a_link() {
    let p = Project::new();
    fs::create_dir_all(p.elsewhere.join("ast/visitor")).unwrap();
    fs::write(p.elsewhere.join("ast/visitor/keep.txt"), "").unwrap();
    fs::write(p.elsewhere.join("ast/keep.json"), "{}").unwrap();
    symlink(&p.elsewhere, p.out.join("cache")).unwrap();
    let mut cache = crate::cache::ExtractionCache::default();
    let _ = cache.cache_dir(&p.root, "ast", None);
    assert!(p.elsewhere.join("ast/visitor/keep.txt").exists());
    assert!(p.elsewhere.join("ast/keep.json").exists());
}

#[test]
fn a_stored_digest_that_is_none_names_no_file() {
    let p = Project::new();
    let source = p.root.join("b.py");
    let options = crate::cache::CacheOptions {
        root: p.root.clone(),
        ..Default::default()
    };
    let result = json!({"nodes":[{"id":"b","label":"b","source_file":"b.py"}],"edges":[]});
    // An index this build wrote, with its digests replaced.
    let mut cache = crate::cache::ExtractionCache {
        granularity_ns: Some(0),
        ..Default::default()
    };
    cache.save(&source, &result, &options).unwrap();
    cache.flush();
    let index = p.out.join("cache/stat-index.json");
    let mut stored: Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    let target = p.elsewhere.join("settings");
    for hash in stored["b.py"]["hashes"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        *hash = json!(text(&target));
    }
    fs::write(&index, stored.to_string()).unwrap();
    let mut cache = crate::cache::ExtractionCache {
        granularity_ns: Some(0),
        ..Default::default()
    };
    let _ = cache.save(&source, &result, &options);
    assert!(!p.elsewhere.join("settings.json").exists());
    assert!(cache.load(&source, &options).unwrap().is_some());
}

#[test]
fn the_daily_backup_copies_no_link() {
    let p = Project::new();
    p.graph("b.py");
    p.write(".graphicle_semantic_marker", &json!({}));
    fs::write(p.elsewhere.join("key"), "private\n").unwrap();
    symlink(p.elsewhere.join("key"), p.out.join("cost.json")).unwrap();
    let mut d = crate::build::Diagnostics::default();
    crate::export::backup_if_protected_at(&p.out, "2026-01-01", &mut d);
    assert!(
        p.out.join("2026-01-01/graph.json").exists(),
        "{:?}",
        d.stderr
    );
    assert!(!p.out.join("2026-01-01/cost.json").exists());
}

#[test]
fn an_external_node_does_not_take_another_projects_place() {
    let p = Project::new();
    let mut store = crate::global_graph::GlobalStore::new(p.elsewhere.join("store"));
    let graph = |name: &str, nodes: Value| {
        let path = p.elsewhere.join(name);
        fs::write(&path, json!({"nodes":nodes,"links":[]}).to_string()).unwrap();
        path
    };
    let own = graph(
        "own.json",
        json!([{"id":"symbol","label":"symbol()","source_file":"own.py"},
            {"id":"react","label":"react","external":true,"source_file":""}]),
    );
    let other = graph(
        "other.json",
        json!([{"id":"own::symbol","label":"changed","external":true,"source_file":"x.py"},
            {"id":"react","label":"react","external":true,"source_file":""}]),
    );
    store.add(&own, "own").unwrap();
    store.add(&other, "other").unwrap();
    let global = store.load_graph().unwrap();
    let label = |id: &str| {
        global
            .nodes()
            .iter()
            .find(|n| n.id == json!(id))
            .and_then(|n| n.attributes.get("label").cloned())
    };
    assert_eq!(label("own::symbol"), Some(json!("symbol()")));
    assert_eq!(label("react"), Some(json!("react")));
}

#[test]
fn settings_read_through_a_link_are_not_quoted() {
    let p = Project::new();
    let secret = p.elsewhere.join("token");
    fs::write(&secret, "s3cret-token-text\n").unwrap();
    symlink(&secret, p.root.join(".graphiclerc")).unwrap();
    let error = crate::rcfile::load_rc_file(&p.root)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("s3cret"), "{error}");
    // The project's own file is quoted, and a linked one still read.
    fs::remove_file(p.root.join(".graphiclerc")).unwrap();
    fs::write(p.root.join(".graphiclerc"), "no equals sign\n").unwrap();
    let error = crate::rcfile::load_rc_file(&p.root)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no equals sign"), "{error}");
    fs::write(&secret, "query_depth=3\n").unwrap();
    fs::remove_file(p.root.join(".graphiclerc")).unwrap();
    symlink(&secret, p.root.join(".graphiclerc")).unwrap();
    let settings = crate::rcfile::load_rc_file(&p.root).unwrap();
    assert_eq!(settings.query_depth, Some(3));
}

fn zipped(path: &Path, files: &[(&str, &str)]) {
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, content) in files {
        archive.start_file(*name, options).unwrap();
        archive.write_all(content.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
}
fn word(path: &Path, rows: &str) {
    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    zipped(
        path,
        &[(
            "word/document.xml",
            &format!(
                r#"<w:document xmlns:w="{W}"><w:body><w:tbl>{rows}</w:tbl></w:body></w:document>"#
            ),
        )],
    );
}

/// Before the limits, the first of these asked for 24 TB and ended the
/// process, so it runs in a process of its own.
#[test]
fn numbers_in_a_word_table_are_limited() {
    let limits = crate::detect::DocumentLimits::default();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("t.docx");
    let cell = |props: &str, text: &str| {
        format!("<w:tc><w:tcPr>{props}</w:tcPr><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>")
    };
    word(
        &path,
        &format!(
            r#"<w:tr><w:trPr><w:gridBefore w:val="1000000000000"/></w:trPr>{}</w:tr>"#,
            cell("", "a")
        ),
    );
    assert_eq!(crate::detect::docx_to_markdown(&path, limits), "");
    // A wide cell repeated: refused past the text limit.
    let wide = cell(r#"<w:gridSpan w:val="16384"/>"#, &"x".repeat(1000));
    word(&path, &format!("<w:tr>{wide}</w:tr>").repeat(50));
    let small = crate::detect::DocumentLimits {
        decompressed_bytes: 1 << 20,
        ..limits
    };
    assert_eq!(crate::detect::docx_to_markdown(&path, small), "");
    // Ordinary spans, offsets and merges read as before.
    word(
        &path,
        &format!(
            r#"<w:tr>{}{}</w:tr><w:tr><w:trPr><w:gridBefore w:val="1"/></w:trPr>{}{}</w:tr>"#,
            cell(r#"<w:gridSpan w:val="2"/>"#, "a"),
            cell(r#"<w:vMerge w:val="restart"/>"#, "b"),
            cell("", "c"),
            cell("<w:vMerge/>", ""),
        ),
    );
    assert_eq!(
        crate::detect::docx_to_markdown(&path, limits),
        "| a | a | b |\n| --- | --- | --- |\n| c | b |"
    );
}

fn sheet(path: &Path, rows: &str, extra: &[(&str, &str)]) {
    let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S" sheetId="1" r:id="r1"/></sheets></workbook>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let data = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#
    );
    let package = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let mut files = vec![
        ("_rels/.rels", package),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", rels),
        ("xl/worksheets/sheet1.xml", data.as_str()),
    ];
    files.extend_from_slice(extra);
    zipped(path, &files);
}

#[test]
fn cells_far_apart_make_no_grid() {
    let limits = crate::detect::DocumentLimits::default();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("s.xlsx");
    // 1,048,576 rows by 90 columns: 94 million cells, two of them given.
    sheet(
        &path,
        r#"<row r="1"><c r="A1"><v>1</v></c></row><row r="1048576"><c r="CL1048576"><v>2</v></c></row>"#,
        &[],
    );
    let started = std::time::Instant::now();
    let text = crate::detect::xlsx_to_markdown(&path, limits);
    assert_eq!(text.lines().count(), 4, "{}", text.len());
    assert!(text.starts_with("## Sheet: S\n| 1 |  |"), "{text}");
    assert!(text.ends_with("|  | 2 |"), "{text}");
    assert!(started.elapsed().as_secs() < 5);
    // Ordinary sheets read as before: an offset, a gap, a repeated cell.
    sheet(
        &path,
        r#"<row r="2"><c r="B2"><v>1</v></c><c r="D2"><v>3</v></c></row><row r="4"><c r="C4"><v>5</v></c><c r="C4"><v>6</v></c></row>"#,
        &[],
    );
    assert_eq!(
        crate::detect::xlsx_to_markdown(&path, limits),
        "## Sheet: S\n|  | 1 |  | 3 |\n| --- | --- | --- | --- |\n|  |  | 6 |  |"
    );
}

fn pdf(objects: &str) -> String {
    format!("%PDF-1.5\n{objects}\nstartxref\n9\n%%EOF\n")
}

#[test]
fn a_pdf_with_sizes_out_of_range_is_not_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("p.pdf");
    fs::write(
        &path,
        pdf("1 0 obj\n<< /Type /XRef /Size 2 /W [ 4000000000000 1 1 ] /Length 3 >>\nstream\nabc\nendstream\nendobj"),
    )
    .unwrap();
    assert_eq!(
        crate::detect::extract_pdf_text(&path, crate::detect::DocumentLimits::default()),
        ""
    );
}

/// The guard itself, without a scan and without a [`crate::stored_paths::Home`]:
/// only a share the user named is looked at.
#[test]
fn outside_a_scan_only_a_named_share_is_looked_at() {
    let p = Project::new();
    let (file, folder) = (p.elsewhere.join("a.py"), remote(&p.elsewhere));
    let away = PathBuf::from(remote(&file));
    assert!(!crate::fsutil::may_look_at(&away));
    assert!(!crate::fsutil::may_follow(&away));
    assert!(crate::fsutil::resolve_missing(&away).is_err());
    assert!(!crate::inputs::is_file(&away));
    assert!(crate::extractors::resolution_paths::resolve_cached(&away).is_err());
    assert!(crate::fsutil::may_look_at(&file));
    // A project the user keeps on that share is read as before.
    let scan = crate::fsutil::begin_scan(Path::new(&folder));
    assert!(crate::fsutil::may_look_at(&away));
    drop(scan);
    crate::stored_paths::choose_folder(Path::new(&folder));
    let found = crate::detect::Detector::default()
        .detect(Path::new(&folder), &Default::default())
        .unwrap();
    assert!(
        found["files"]["code"].to_string().contains("a.py"),
        "{found}"
    );
}

/// A page that draws a form that draws itself: without a limit the reader's
/// stack runs out, which ends the process.
#[test]
fn a_pdf_form_that_draws_itself_is_not_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("f.pdf");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 99 99] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /A 5 0 R >> >> >>",
        "<< /Length 5 >>\nstream\n/A Do\nendstream",
        "<< /Type /XObject /Subtype /Form /BBox [0 0 9 9] /Resources << /XObject << /A 5 0 R >> >> /Length 5 >>\nstream\n/A Do\nendstream",
    ];
    let (mut text, mut places) = (String::from("%PDF-1.4\n"), vec![]);
    for (index, object) in objects.iter().enumerate() {
        places.push(text.len());
        text.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let start = text.len();
    text.push_str("xref\n0 6\n0000000000 65535 f \n");
    for place in places {
        text.push_str(&format!("{place:010} 00000 n \n"));
    }
    text.push_str(&format!(
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
    ));
    fs::write(&path, &text).unwrap();
    assert!(pdf_extract::Document::load_mem(text.as_bytes()).is_ok());
    assert_eq!(
        crate::detect::extract_pdf_text(&path, crate::detect::DocumentLimits::default()),
        ""
    );
}

/// A manifest that is asked for beside the scanned files or above the project
/// is not read through a link to another machine, and is through any other
/// (`go.mod` and `conf.py`: tests/linked_inputs.rs).
#[test]
fn a_file_beside_the_sources_is_not_read_through_a_link_to_another_machine() {
    let p = Project::new();
    let write = |name: &str, text: &str| {
        let path = p.elsewhere.join(name);
        fs::write(&path, text).unwrap();
        path
    };
    let linked = |name: &str, target: &Path, ask: &dyn Fn() -> bool| {
        let link = p.root.join(name);
        let mut found = vec![];
        for spelled in [remote(target), text(target)] {
            symlink(spelled, &link).unwrap();
            crate::fsutil::forget_link_checks();
            found.push(ask());
            fs::remove_file(&link).unwrap();
        }
        assert_eq!(found, [false, true], "{name}");
    };
    fs::create_dir(p.root.join("lib")).unwrap();
    for (name, text) in [
        ("pnpm-workspace.yaml", "packages: []\n"),
        ("package.json", r#"{"workspaces":["lib"]}"#),
    ] {
        let file = write(name, text);
        linked(name, &file, &|| {
            crate::watch_gate::workspace_above(&p.root.join("lib"))
        });
    }
    let providers = write("providers.json", "{}");
    linked("providers.json", &providers, &|| {
        let mut said = crate::build::Diagnostics::default();
        let mut settings = crate::llm_config::Configuration::builtins(Default::default());
        let (none, local) = (p.root.join("none"), p.root.join("providers.json"));
        settings.load_custom(&none, &local, &mut said);
        !said.stderr.is_empty()
    });
    let pubspec = write("pubspec.yaml", "name: shop\n");
    linked("pubspec.yaml", &pubspec, &|| {
        crate::extractors::precise_dart::pubspec_name(&p.root).is_some()
    });
}

/// The module resolver of `--precise` looks at no file on another machine,
/// whether an import names it or a package or a configuration is a link.
#[cfg(feature = "precise-js")]
#[test]
fn an_import_of_a_file_on_another_machine_is_not_looked_for() {
    let p = Project::new();
    let module = p.elsewhere.join("a.js");
    fs::write(&module, "export function far() { return 1; }\n").unwrap();
    let calls = |import: &str| {
        crate::fsutil::forget_link_checks();
        let path = p.root.join("b.js");
        fs::write(
            &path,
            format!(
                "import {{ far }} from '{import}';\nexport function near() {{ return far(); }}\n"
            ),
        )
        .unwrap();
        crate::extractors::precise_js::resolves(&path, import)
    };
    assert!(!calls(&remote(&p.elsewhere.join("a"))));
    assert!(calls(&text(&p.elsewhere.join("a"))));
    symlink(remote(&p.elsewhere), p.root.join("linked")).unwrap();
    assert!(!calls("./linked/a"));
    fs::remove_file(p.root.join("linked")).unwrap();
    symlink(&p.elsewhere, p.root.join("linked")).unwrap();
    assert!(calls("./linked/a"));
}
