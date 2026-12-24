//! What becomes of a file that is too deep, too long or odd: it is kept and
//! named, and an ordinary file beside it reads as it always did.
use graphicle::graph::Graph;
use graphicle_memory::graph::cross_repo_imports::{
    ExportIndex, PackageManifest, link, package_identities, sources_below,
};
use graphicle_memory::structure::analyze;
use graphicle_memory::text;
use serde_json::{Value, json};

fn shadowed(analysis: &Value) -> Vec<&str> {
    analysis["shadowed_bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|binding| binding["name"].as_str().unwrap())
        .collect()
}

#[test]
fn the_names_of_a_pattern_are_read_however_deep_they_stand() {
    for levels in [1, 3, 20_000] {
        let (open, close) = ("[".repeat(levels), "]".repeat(levels));
        let read = analyze("a.js", &format!("var {open}a, b{close} = 0;\n")).unwrap();
        assert_eq!(shadowed(&read), ["a", "b"], "{levels}");
        let read = analyze("a.js", &format!("x{} = 1;\n", ".y".repeat(levels))).unwrap();
        assert_eq!(shadowed(&read), ["x"], "{levels}");
    }
    // The order and the forms of ordinary patterns.
    let read = analyze(
        "a.ts",
        "function f({ a, b: [c, ...d] }: T, e = g, ...h: U[]) { let { i = 1 } = e; j.k[l] = 2; }\n",
    )
    .unwrap();
    assert_eq!(shadowed(&read), ["a", "c", "d", "e", "h", "i", "j"]);
}

#[test]
fn json_with_comments_and_commas_is_read_as_before() {
    let configuration =
        |text: &str| analyze("tsconfig.json", text).unwrap()["module_configuration"].clone();
    let wanted = json!({"extends":"./a","compilerOptions":{"paths":{"@/*":["src/*, //"]}}});
    for text in [
        r#"{"extends":"./a","compilerOptions":{"paths":{"@/*":["src/*, //"]}}}"#,
        "\u{feff}{ // c\n\"extends\": \"./a\", /* , */ \"compilerOptions\": {\"paths\": {\"@/*\": [\"src/*, //\",],},}, /* x */ // y\n}",
        "{\"extends\":\"./a\",\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*, //\",,,/**/,]}},\n,}",
    ] {
        assert_eq!(configuration(text), wanted, "{text}");
    }
    let many = format!("{{\"extends\":\"./a\"{}}}", ",/* */".repeat(20_000));
    assert_eq!(configuration(&many), json!({"extends":"./a"}));
    for broken in [
        r#"{"extends":"./a" "b"}"#,
        r#"{"extends":"./a", /* }"#,
        r#"{"extends":"./a}"#,
        r#"{,"extends":"./a"}"#,
    ] {
        assert!(configuration(broken).is_null(), "{broken}");
    }
}

#[test]
fn a_file_nested_past_a_scanner_is_searchable_as_text_and_named() {
    for (path, open, close) in [
        ("a.ml", "(*", "*)"),
        ("a.astro", "`${", "}`"),
        ("a.kt", "\"${", "}\""),
    ] {
        let nested = |n: usize| format!("{}x{}\n", open.repeat(n), close.repeat(n));
        let read = analyze(path, &nested(60_000)).unwrap();
        assert_eq!(read["parser"], "text", "{path}");
        let issue = read["issues"][0].as_str().unwrap();
        assert!(
            issue.starts_with("Not analysed: more than "),
            "{path}: {issue}"
        );
        assert!(read["skipped"].is_string(), "{path}");
        let read = analyze(path, &nested(20)).unwrap();
        assert_eq!(read["parser"], "tree-sitter-language-pack", "{path}");
    }
}

#[test]
fn a_long_text_counts_as_its_parts_do() {
    // Short enough for one pass, and longer than one: the same count as the
    // sum of its lines, which no token crosses.
    let line = "The quick brown fox: 1234 jumps_over(the, lazy) dog's back.\n";
    let of_line = text::count(line);
    for lines in [1, 100, 20_000] {
        assert_eq!(text::count(&line.repeat(lines)), of_line * lines);
    }
    assert!(text::count(&format!("a{}b", " ".repeat(1_100_000))) > 1000);
}

fn importer(name: &str) -> Graph {
    Graph::from_node_link(
        &json!({"directed":true,"multigraph":false,"graph":{},"nodes":[
            {"id":"m","label":name,"source_file":name,"relpath":name},
            {"id":"ref_react","label":"react","file_type":"concept","type":"external","external":true,"source_file":""}],
            "links":[{"source":"m","target":"ref_react","relation":"imports_from"}]}),
        "links",
    )
    .unwrap()
}

fn react() -> ExportIndex {
    serde_json::from_value(json!({"repo":"other","packages":[{"ecosystem":"node","name":"react",
        "version":"18.2.0","root":"","manifest":"package.json","import_roots":["react"]}],
        "modules":{"react":{"module_path":"react","node_id":"index","relpath":"index.js","derivation":"main",
            "symbols":{"useState":{"name":"useState","node_id":"s","kind":"function","relpath":"index.js"}}}}}))
    .unwrap()
}

#[test]
fn a_clause_that_is_no_clause_leaves_the_imports_beside_it() {
    let sources = |_: &str| {
        Some("// import } { from 'react'\nimport { useState } from 'react';\n".to_string())
    };
    let report = link(&importer("m.js"), "r", None, &[], &[react()], &sources);
    assert!(
        report
            .edges
            .iter()
            .any(|edge| edge.symbol.as_deref() == Some("useState") && edge.line == Some(2)),
        "{report:?}"
    );
    assert!(report.failed_files.is_empty());
}

#[test]
fn every_condition_of_an_export_is_asked_once() {
    let nested = |depth: usize, inner: &str| {
        format!(
            r#"{{"name":"a","exports":{{".":{}{inner}{}}}}}"#,
            r#"{"import":"#.repeat(depth),
            "}".repeat(depth)
        )
    };
    let read = |text: String| package_identities(&[PackageManifest::new("package.json", text)]);
    assert!(read(nested(100, "1"))[0].exports_map.is_empty());
    assert_eq!(
        read(nested(100, r#""./dist/a.js""#))[0].exports_map["."],
        "dist/a"
    );
    // The known conditions in their order, then the others.
    let order = r#"{"name":"a","exports":{".":{"custom":"./x.js","types":"./t.d.ts","require":{"production":"./r.js"}}}}"#;
    assert_eq!(read(order.to_string())[0].exports_map["."], "r");
}

#[test]
fn a_source_named_outside_the_project_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(base.join("beside.js"), "outside").unwrap();
    std::fs::write(root.join("src/a.js"), "inside").unwrap();
    let read = sources_below(&root);
    assert_eq!(read("src/a.js").as_deref(), Some("inside"));
    assert_eq!(read("./src/a.js").as_deref(), Some("inside"));
    let absolute = base.join("beside.js");
    for outside in [
        "../beside.js",
        "src/../../beside.js",
        absolute.to_str().unwrap(),
        "src",
        "",
    ] {
        assert_eq!(read(outside), None, "{outside}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&absolute, root.join("out.js")).unwrap();
        std::os::unix::fs::symlink(root.join("src"), root.join("in")).unwrap();
        assert_eq!(read("out.js"), None);
        assert_eq!(read("in/a.js").as_deref(), Some("inside"));
    }
}

/// A file with tens of thousands of imports, each used by name, is linked in
/// the time it takes to read it.
#[test]
fn many_imports_of_one_file_are_linked_in_one_pass() {
    let count = 40_000;
    let mut text = String::from("package m\n");
    let mut nodes = vec![json!({"id":"m","label":"m.go","source_file":"m.go","relpath":"m.go"})];
    let mut links = Vec::new();
    for i in 0..count {
        text.push_str(&format!("import a{i} \"x.y/p{i}\"\n"));
        nodes.push(
            json!({"id":format!("go_pkg_x_y_p{i}"),"label":format!("x.y/p{i}"),
            "file_type":"concept","type":"external","external":true,"source_file":""}),
        );
        links.push(json!({"source":"m","target":format!("go_pkg_x_y_p{i}"),
            "relation":"imports_from"}));
    }
    for i in 0..count {
        text.push_str(&format!("var _ = a{i}.New{i}\n"));
    }
    let graph = Graph::from_node_link(
        &json!({"directed":true,"multigraph":false,"graph":{},"nodes":nodes,"links":links}),
        "links",
    )
    .unwrap();
    let last = format!("x.y/p{}", count - 1);
    let exporter: ExportIndex = serde_json::from_value(json!({"repo":"other","packages":[
        {"ecosystem":"go","name":"x.y","root":"","manifest":"go.mod","import_roots":[last]}],
        "modules":{last.clone():{"module_path":last,"node_id":"p","relpath":"p.go","derivation":"path",
            "symbols":{"New39999":{"name":"New39999","node_id":"n","kind":"function","relpath":"p.go"}}}}}))
    .unwrap();
    let started = std::time::Instant::now();
    let report = link(&graph, "r", None, &[], &[exporter], &|_: &str| {
        Some(text.clone())
    });
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
    assert_eq!(report.external_imports, count);
    assert_eq!(report.edges.len(), 1);
    assert_eq!(report.edges[0].symbol.as_deref(), Some("New39999"));
    assert_eq!(report.unresolved.len(), count - 1);
}

/// A manifest whose tables nest deeper than any project's is no package; an
/// ordinary one reads as before.
#[test]
fn a_manifest_of_tables_in_one_another_names_no_package() {
    let packages = |rest: &str| {
        let text = format!("[project]\nname = \"a\"\n{rest}\n");
        package_identities(&[PackageManifest::new("pyproject.toml", text)]).len()
    };
    assert_eq!(
        packages("[tool.x.'y.z']\nw = {a.b = [{c.d = 1.5}], e = \"{{{\"}"),
        1
    );
    let deep = format!("x = {}1{}", "{a.a.a.a.a.a = ".repeat(20), "}".repeat(20));
    assert_eq!(packages(&deep), 0);
}
