// Adapted from Graphify 0.9.131 (c5087be8, #6108), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_anonymous_type_targets.py
//! A Java anonymous class (`new Listener() { ... }`) owns its methods but
//! is never a named type: `class Client implements View.Listener` binds
//! the real interface (or stays a stub), from Java or Kotlin, also after
//! an incremental rebuild.
use graphicle::api::{ExtractOptions, extract};
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const SITE: &str = "package demo;
import api.View;
class Registration extends View {
    void register(View view) {
        view.listen(new Listener() {
            public void onClick() {}
        });
    }
}
";

const VIEW: &str = "package api;
public class View {
    public interface Listener { void onClick(); }
    public void listen(Listener listener) {}
}
";

fn write(root: &Path, rel: &str, body: &str) -> PathBuf {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, body).unwrap();
    p
}

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn relative(root: &Path, file: &Value) -> String {
    let file = file.as_str().unwrap_or("").replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    file.strip_prefix(&format!("{root}/"))
        .unwrap_or(&file)
        .to_string()
}

#[test]
fn anonymous_class_cannot_supply_a_named_interface() {
    for language in ["java", "kt"] {
        for include_definition in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let mut files = vec![write(&root, "Registration.java", SITE)];
            let client_name = format!("Client.{language}");
            let client = if language == "java" {
                "package demo;
import api.View;
class Client implements View.Listener {
    public void onClick() {}
}
"
            } else {
                "package demo
import api.View
class Client : View.Listener {
    override fun onClick() {}
}
"
            };
            files.push(write(&root, &client_name, client));
            if include_definition {
                files.push(write(&root, "View.java", VIEW));
            }
            let cache = tempfile::tempdir().unwrap();
            let result = extract(
                &files,
                &ExtractOptions {
                    root: Some(root.clone()),
                    cache_root: Some(cache.path().to_path_buf()),
                    parallel: false,
                    ..Default::default()
                },
            )
            .unwrap();
            let case = format!("{language} definition={include_definition}");
            let nodes: BTreeMap<String, Value> = result["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
                .collect();
            let file_of = |id: &Value| relative(&root, &nodes[id.as_str().unwrap()]["source_file"]);
            let anon: Vec<&Value> = nodes
                .values()
                .filter(|n| {
                    n["label"] == "Listener"
                        && relative(&root, &n["source_file"]) == "Registration.java"
                })
                .collect();
            assert_eq!(anon.len(), 1, "{case}");
            let anon_id = anon[0]["id"].clone();
            assert!(
                edges(&result)
                    .iter()
                    .any(|e| e["relation"] == "method" && e["source"] == anon_id),
                "{case}"
            );
            let targets: Vec<&Value> = edges(&result)
                .iter()
                .filter(|e| {
                    e["relation"] == "implements"
                        && nodes[e["source"].as_str().unwrap()]["label"] == "Client"
                })
                .map(|e| &nodes[e["target"].as_str().unwrap()])
                .collect::<Vec<_>>();
            assert_eq!(targets.len(), 1, "{case}");
            assert_eq!(targets[0]["label"], "Listener", "{case}");
            let expected = if include_definition { "View.java" } else { "" };
            assert_eq!(
                relative(&root, &targets[0]["source_file"]),
                expected,
                "{case}"
            );
            let dispatch: BTreeSet<(String, String)> = edges(&result)
                .iter()
                .filter(|e| e["relation"] == "dispatches_to")
                .map(|e| (file_of(&e["source"]), file_of(&e["target"])))
                .collect();
            if include_definition && language == "java" {
                assert!(
                    dispatch.contains(&("View.java".to_string(), client_name.clone())),
                    "{case}: {dispatch:?}"
                );
            }
            assert!(
                !dispatch
                    .iter()
                    .any(|(source, _)| source == "Registration.java"),
                "{case}: {dispatch:?}"
            );
        }
    }
}

#[test]
fn incremental_rebuild_does_not_rebind_to_unchanged_anonymous_class() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap().join("proj");
    write(&project, "Registration.java", SITE);
    let argv: Vec<String> = [
        "extract",
        project.to_str().unwrap(),
        "--code-only",
        "--no-cluster",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let before = graphicle::cli::run(&argv);
    assert_eq!(before.exit_code, 0, "{}{}", before.stdout, before.stderr);
    let client = write(
        &project,
        "Worker.java",
        "package demo;
import api.View;
class Worker implements View.Listener {
    public void onClick() {}
}
",
    );
    let options = RebuildOptions {
        changed_paths: Some(vec![client]),
        no_cluster: true,
        acquire_lock: false,
        ..Default::default()
    };
    let result = watch::rebuild(&project, &options).unwrap();
    assert!(result.success, "{:?}", result.messages);
    let graph = project
        .join(graphicle::paths::OUT_DIR.as_str())
        .join("graph.json");
    let data: Value = serde_json::from_str(&fs::read_to_string(&graph).unwrap()).unwrap();
    let nodes = data["nodes"].as_array().unwrap();
    let anonymous: Vec<&Value> = nodes
        .iter()
        .filter(|n| n["_java_anonymous"] == true)
        .collect();
    assert_eq!(anonymous.len(), 1, "{anonymous:?}");
    assert!(nodes.iter().any(|n| n["label"] == "Worker"));
    assert!(
        !edges(&data)
            .iter()
            .any(|e| { e["relation"] == "implements" && e["target"] == anonymous[0]["id"] })
    );
}
