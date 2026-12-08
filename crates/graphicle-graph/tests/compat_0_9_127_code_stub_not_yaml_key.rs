// Adapted from Graphify 0.9.127 (77fd04fa), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_code_stub_not_yaml_key.py
//! A name referenced from code never binds to a YAML mapping key of the
//! same name: a Python Typer `@app.command()` stub no longer lands on the
//! `command:` key of a docker-compose file, and a real code definition wins
//! once the key is ruled out.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;

const APP: &str = "import typer\n\napp = typer.Typer()\n\n\n@app.command()\ndef add(text: str) -> None:\n    print(text)\n";
const COMPOSE: &str = "services:\n  api:\n    image: example/api\n    command: uvicorn main:app\n";

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn edges(r: &Value) -> &Vec<Value> {
    r.get("edges")
        .or_else(|| r.get("links"))
        .and_then(Value::as_array)
        .unwrap()
}

fn node(r: &Value, label: &str, file: &str) -> String {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["label"] == label
                && n["source_file"]
                    .as_str()
                    .is_some_and(|s| s.replace('\\', "/").ends_with(file))
        })
        .and_then(|n| n["id"].as_str())
        .unwrap_or_else(|| panic!("{label} {file}"))
        .to_string()
}

fn targets(r: &Value, source: &str) -> BTreeSet<String> {
    edges(r)
        .iter()
        .filter(|e| e["source"] == source && e["relation"] == "references")
        .filter_map(|e| e["target"].as_str().map(str::to_string))
        .collect()
}

fn only_contained(r: &Value, key: &str) -> bool {
    !edges(r)
        .iter()
        .any(|e| e["target"] == key && e["relation"] != "contains")
}

#[test]
fn python_decorator_does_not_bind_to_a_yaml_key() {
    let r = run(&[("cli/app.py", APP), ("server/docker-compose.yaml", COMPOSE)]);
    let key = node(&r, "command", "server/docker-compose.yaml");
    let add = node(&r, "add()", "cli/app.py");
    assert!(!targets(&r, &add).contains(&key));
    assert!(only_contained(&r, &key), "{:?}", edges(&r));
}

#[test]
fn typescript_type_reference_does_not_bind_to_a_yaml_key() {
    let r = run(&[
        ("src/use.ts", "export function run(cfg: image): void {}\n"),
        ("deploy/app.yaml", COMPOSE),
    ]);
    let key = node(&r, "image", "deploy/app.yaml");
    assert!(only_contained(&r, &key), "{:?}", edges(&r));
}

#[test]
fn a_real_definition_still_wins_once_the_yaml_key_is_ruled_out() {
    let r = run(&[
        ("cli/app.py", APP),
        ("cli/commands.py", "def command(fn):\n    return fn\n"),
        ("server/docker-compose.yaml", COMPOSE),
    ]);
    let add = node(&r, "add()", "cli/app.py");
    let refs = targets(&r, &add);
    assert!(
        refs.contains(&node(&r, "command()", "cli/commands.py")),
        "{refs:?}"
    );
    assert!(!refs.contains(&node(&r, "command", "server/docker-compose.yaml")));
}

#[test]
fn python_class_reference_still_binds_across_files() {
    let r = run(&[
        ("models.py", "class Image:\n    pass\n"),
        (
            "use.py",
            "from models import Image\n\n\ndef load(x: Image) -> None:\n    pass\n",
        ),
        ("deploy/app.yaml", "Image: base\n"),
    ]);
    let load = node(&r, "load()", "use.py");
    assert!(targets(&r, &load).contains(&node(&r, "Image", "models.py")));
}
