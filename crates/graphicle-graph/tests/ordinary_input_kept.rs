//! Limits and boundaries must not change what an ordinary project gives:
//! configuration above the scanned folder, links inside the project, large
//! plain files and names close to a keyword are all read as before.
use graphicle::api::{ExtractOptions, extract};
use graphicle::detect::{DetectOptions, Detector, is_sensitive};
use graphicle::extract::extract_file;
use graphicle::extract_languages::{normalize_cpp_cli, normalize_cpp_export_macros};
use graphicle::extractors::{precise_dart, resolution_types, sln, sql};
use graphicle::{cargo_introspect, manifest_ingest, scip_ingest};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let root = graphicle::path_guard::resolve_missing(&real).unwrap();
    (dir, root)
}

fn run(paths: &[PathBuf], root: &Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn list<'a>(result: &'a Value, key: &str) -> &'a Vec<Value> {
    result[key].as_array().unwrap()
}

fn labels(result: &Value) -> Vec<&str> {
    list(result, "nodes")
        .iter()
        .filter_map(|n| n["label"].as_str())
        .collect()
}

fn file_node<'a>(result: &'a Value, file: &str) -> &'a str {
    list(result, "nodes")
        .iter()
        .find(|n| n["source_file"] == file && n["label"] == file)
        .unwrap_or_else(|| panic!("no file node for {file}"))["id"]
        .as_str()
        .unwrap()
}

fn imports(result: &Value, source: &str, target: &str) -> bool {
    let (source, target) = (file_node(result, source), file_node(result, target));
    list(result, "edges")
        .iter()
        .any(|e| e["source"] == source && e["target"] == target && e["relation"] == "imports_from")
}

#[test]
fn a_large_yaml_file_has_its_nodes() {
    let (_dir, root) = temp();
    let mut text = String::from("apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: big\ndata:\n");
    for i in 0..6_000 {
        text.push_str(&format!("  key{i}: value{i}\n"));
    }
    let path = write(&root.join("config.yaml"), &text);
    let result = run(&[path], &root);
    assert!(
        list(&result, "nodes").len() > 3,
        "{:?}",
        labels(&result).len()
    );
}

/// A scan of `app/src` uses the `tsconfig.json` and `package.json` of `app`.
#[test]
fn js_configuration_above_the_scanned_folder_is_used() {
    let (_dir, top) = temp();
    write(
        &top.join("app/tsconfig.json"),
        r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@/*": ["src/*"]}}}"#,
    );
    write(
        &top.join("app/package.json"),
        r##"{"name": "app", "imports": {"#inner": "./src/inner.ts"}}"##,
    );
    let root = top.join("app/src");
    let paths = [
        write(&root.join("alias.ts"), "export const alias = 1;\n"),
        write(&root.join("inner.ts"), "export const inner = 1;\n"),
        write(&root.join("based.ts"), "export const based = 1;\n"),
        write(
            &root.join("main.ts"),
            "import { alias } from '@/alias';\n\
             import { inner } from '#inner';\n\
             import { based } from 'src/based';\n\
             export const all = [alias, inner, based];\n",
        ),
    ];
    let result = run(&paths, &root);
    for target in ["alias.ts", "inner.ts", "based.ts"] {
        assert!(
            imports(&result, "main.ts", target),
            "{target}: {:#}",
            result["edges"]
        );
    }
}

#[test]
fn a_go_module_above_the_scanned_folder_names_its_packages() {
    let (_dir, top) = temp();
    write(&top.join("go.mod"), "module example.com/m\n");
    let root = top.join("sub");
    let source = write(&root.join("store/store.go"), "package store\n");
    assert_eq!(
        resolution_types::go_import_path_for_file(&source, &root).as_deref(),
        Some("example.com/m/sub/store")
    );
}

/// `build` is a skipped folder name; `Build` is an ordinary one.
#[test]
fn skipped_folder_names_are_compared_with_case() {
    let (_dir, root) = temp();
    // Not on a file system that takes both names for one.
    write(&root.join("Build/kept.py"), "x = 1\n");
    write(&root.join("Target/kept_too.py"), "x = 1\n");
    write(&root.join("nested/build/left.py"), "x = 1\n");
    let found = Detector::default()
        .detect(&root, &DetectOptions::default())
        .unwrap()["files"]
        .to_string();
    assert!(found.contains("kept.py"), "{found}");
    assert!(found.contains("kept_too.py"), "{found}");
    assert!(!found.contains("left.py"), "{found}");
}

#[test]
fn scripts_and_manifests_with_a_secret_sounding_name_are_source() {
    let (_dir, root) = temp();
    let script = write(
        &root.join("scripts/rotate-secrets"),
        "#!/usr/bin/env bash\necho rotate\n",
    );
    assert!(!is_sensitive(&script));
    let manifest = write(
        &root.join("credentials/go.mod"),
        "module example.com/credentials\n",
    );
    assert!(!is_sensitive(&manifest));
    // A data file of the same names stays a secret.
    assert!(is_sensitive(&write(&root.join("scripts/secrets"), "k=v\n")));
}

/// Detection lists a link whose target is inside the project, so reading it
/// must work too.
#[cfg(unix)]
#[test]
fn a_linked_data_file_inside_the_project_is_read() {
    let (_dir, root) = temp();
    let service = "apiVersion: v1\nkind: Service\nmetadata:\n  name: web\n";
    write(&root.join("real/one.txt"), service);
    write(
        &root.join("real/two.txt"),
        r#"{"name": "linked", "dependencies": {"left-pad": "1.0.0"}}"#,
    );
    let yaml = root.join("service.yaml");
    let package = root.join("package.json");
    std::os::unix::fs::symlink("real/one.txt", &yaml).unwrap();
    std::os::unix::fs::symlink("real/two.txt", &package).unwrap();
    for path in [yaml, package] {
        let result = extract_file(&path, Some(&root));
        assert!(result.get("error").is_none_or(Value::is_null), "{result}");
        assert!(list(&result, "nodes").len() > 1, "{result}");
    }
}

#[test]
fn a_solution_keeps_the_projects_beside_its_folder() {
    let (_dir, root) = temp();
    let path = write(
        &root.join("App/App.sln"),
        "Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Lib\", \"..\\Lib\\Lib.csproj\", \"{11111111-1111-1111-1111-111111111111}\"\nEndProject\n",
    );
    let result = sln::extract_sln(&path);
    assert!(labels(&result).contains(&"Lib"), "{result}");
    assert!(result.to_string().contains("Lib.csproj"), "{result}");
}

#[test]
fn an_export_macro_before_a_capital_name_and_final_is_blanked() {
    let source = b"class CORE_API UUID final : Base {\n};\nclass FOO final {\n};\n";
    let out = normalize_cpp_export_macros(source);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "class          UUID final : Base {\n};\nclass FOO final {\n};\n"
    );
}

#[test]
fn nested_cli_handles_are_all_blanked() {
    let out = normalize_cpp_cli(b"ref class A { List<String^>^>; };\n").unwrap();
    assert!(!out.contains(&b'^'), "{}", String::from_utf8_lossy(&out));
}

#[test]
fn a_package_member_named_like_a_block_keyword_ends_there() {
    let (_dir, root) = temp();
    let path = write(
        &root.join("pkg.sql"),
        "CREATE OR REPLACE PACKAGE BODY pkg_demo IS\n\
         \x20 PROCEDURE if_valid IS\n  BEGIN\n    NULL;\n  END if_valid;\n\
         \x20 PROCEDURE loop_items IS\n  BEGIN\n    NULL;\n  END loop_items;\n\
         \x20 PROCEDURE case_close IS\n  BEGIN\n    NULL;\n  END case_close;\n\
         \x20 PROCEDURE last IS\n  BEGIN\n    NULL;\n  END last;\n\
         END pkg_demo;\n/\n",
    );
    let result = sql::extract_sql(&path, None).unwrap();
    let found = labels(&result);
    for member in ["if_valid", "loop_items", "case_close", "last"] {
        let label = format!("pkg_demo.{member}()");
        assert!(found.contains(&label.as_str()), "{label}: {found:?}");
    }
}

#[test]
fn a_comment_in_a_pom_property_is_not_its_value() {
    let pom = manifest_ingest::parse_pom(
        "<project><groupId>g</groupId><artifactId>a</artifactId>\
         <version>${v}</version>\
         <properties><v><!-- keep -->5.3</v></properties></project>",
    )
    .unwrap();
    assert_eq!(pom["version"], "5.3");
}

#[test]
fn a_scip_symbol_after_many_others_is_still_found() {
    let many = (0..50_001)
        .map(|i| json!({"symbol": format!("pkg s{i}#")}))
        .collect::<Vec<_>>();
    let doc = json!({"documents": [
        {"relative_path": "a.py", "symbols": many},
        {"relative_path": "b.py", "symbols": [{"symbol": "pkg target#"}]},
        {"relative_path": "c.py", "symbols": [{
            "symbol": "pkg user#",
            "relationships": [{"symbol": "pkg target#", "is_reference": true}],
        }]},
    ]});
    let result = scip_ingest::ingest_scip_json(&doc, &json!("index.scip"), &json!("python"));
    let target = list(&result, "nodes")
        .iter()
        .find(|n| n["source_file"] == "b.py")
        .unwrap();
    let edges = list(&result, "edges");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["target"], target["id"]);
}

#[test]
fn a_cargo_workspace_may_name_a_member_beside_it() {
    let (_dir, top) = temp();
    write(
        &top.join("shared/Cargo.toml"),
        "[package]\nname = \"shared\"\n",
    );
    write(&top.join("ws/Cargo.toml"), "[workspace]\n");
    let data = toml::from_str("[workspace]\nmembers = [\"../shared\"]\n").unwrap();
    let found = cargo_introspect::member_manifest_paths(&top.join("ws"), &data).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with("shared/Cargo.toml"), "{found:?}");
}

/// The quotation marks inside the string open and close others when the
/// triple-quoted one is not recognised after the syntax error before it.
#[test]
fn an_erlang_triple_quoted_string_after_a_syntax_error_is_one_token() {
    let (_dir, root) = temp();
    let path = write(
        &root.join("m.erl"),
        r#"-module(m).
-record(r, {a b """
  x".
example() -> ok.
"y
  """}).
h() -> ok.
"#,
    );
    let result = extract_file(&path, Some(&root));
    let found = labels(&result);
    assert_eq!(found, ["m.erl", "m", "r", "h/0"], "{result}");
}

/// `$1,$2` reads as the opening tag `$1,$`: numbered parameters must not use
/// up the allowance of tags that are never closed.
#[test]
fn a_dollar_quoted_string_after_many_numbered_parameters_is_read() {
    let parameters = (1..=40)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "INSERT INTO t VALUES ({parameters});\nSELECT $body$it's$body$;\nCREATE TABLE later (id INT);\n"
    );
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&graphicle_tree_sitter_sql::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(&source, None).unwrap();
    assert!(
        !tree.root_node().has_error(),
        "{}",
        tree.root_node().to_sexp()
    );
}

/// Runs `work` on a thread of its own: opening a named pipe that nobody
/// writes to waits for ever.
#[cfg(unix)]
fn returns(work: impl FnOnce() + Send + 'static) -> bool {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    wait.recv_timeout(std::time::Duration::from_secs(20))
        .is_ok()
}

#[cfg(unix)]
fn pipe(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status();
    assert!(status.unwrap().success());
}

#[cfg(unix)]
#[test]
fn a_named_pipe_in_place_of_a_pubspec_does_not_hang() {
    let (_dir, root) = temp();
    pipe(&root.join("pubspec.yaml"));
    write(&root.join("a.dart"), "void main() {}\n");
    assert!(returns(move || {
        let mut nodes = vec![json!({"id": "a", "label": "a.dart", "source_file": "a.dart"})];
        precise_dart::resolve(&mut nodes, &mut [], &[], &root);
    }));
}

#[cfg(unix)]
#[test]
fn a_named_pipe_in_place_of_a_sphinx_configuration_does_not_hang() {
    let (_dir, root) = temp();
    pipe(&root.join("conf.py"));
    assert!(returns(move || {
        assert!(!graphicle::extractors::rst::is_sphinx_txt(
            &root.join("page.txt")
        ));
    }));
}

/// A scan of a package's `lib` folder finds the package's name above it.
#[test]
fn a_pubspec_directly_above_the_scanned_folder_names_the_package() {
    let (_dir, top) = temp();
    write(&top.join("app/pubspec.yaml"), "name: app\n");
    let root = top.join("app/lib");
    write(&root.join("a.dart"), "import 'package:app/b.dart';\n");
    write(&root.join("b.dart"), "class B {}\n");
    let mut nodes = vec![
        json!({"id": "a", "label": "a.dart", "source_file": "a.dart"}),
        json!({"id": "b", "label": "b.dart", "source_file": "b.dart"}),
        json!({"id": "uri", "label": "package:app/b.dart", "source_file": null}),
    ];
    let mut edges = vec![
        json!({"source": "a", "target": "uri", "relation": "imports", "source_location": "L1"}),
    ];
    precise_dart::resolve(&mut nodes, &mut edges, &[], &root);
    assert_eq!(edges[0]["target"], "b", "{edges:?}");
}

/// A name that a search gave up on, being too many files away, is still
/// found from a nearer file.
#[cfg(feature = "precise-js")]
#[test]
fn a_far_export_lookup_does_not_hide_a_near_one() {
    let (_dir, root) = temp();
    let mut files = vec![
        write(
            &root.join("a.ts"),
            "import { x } from './f0';\nexport function far() { x(); }\n",
        ),
        write(
            &root.join("b.ts"),
            "import { x } from './f10';\nexport function near() { x(); }\n",
        ),
    ];
    for i in 0..20 {
        files.push(write(
            &root.join(format!("f{i}.ts")),
            &format!("export {{ x }} from './f{}';\n", i + 1),
        ));
    }
    files.push(write(
        &root.join("f20.ts"),
        "export function x() { return 1; }\n",
    ));
    let nodes = vec![
        json!({"id": "far", "label": "far()", "source_file": "a.ts", "source_location": "L2"}),
        json!({"id": "near", "label": "near()", "source_file": "b.ts", "source_location": "L2"}),
        json!({"id": "x", "label": "x()", "source_file": "f20.ts", "source_location": "L1"}),
    ];
    let mut edges = vec![];
    graphicle::extractors::precise_js::resolve(&files, &nodes, &mut edges, &[], &[], &root);
    assert!(
        edges
            .iter()
            .any(|e: &Value| e["source"] == "near" && e["target"] == "x"),
        "{edges:?}"
    );
}
