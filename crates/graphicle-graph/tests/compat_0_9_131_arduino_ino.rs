// Adapted from Graphify 0.9.131 (9f155b17, #6148), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_arduino_ino_extraction.py
//! An Arduino `.ino` sketch is classified and extracted as plain C++, and
//! its calls resolve to a sibling header's definition.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn run(root: &Path, files: &[(&str, &str)]) -> Value {
    let mut paths = vec![];
    for (name, source) in files {
        let p = root.join(name);
        fs::write(&p, source).unwrap();
        paths.push(p);
    }
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn ino_file_classifies_as_code() {
    let dir = tempfile::tempdir().unwrap();
    let sketch = dir.path().join("sketch.ino");
    fs::write(&sketch, "void setup() {}\nvoid loop() {}\n").unwrap();
    assert_eq!(
        graphicle::detect::classify_file(&sketch).map(|t| t.as_str()),
        Some("code")
    );
}

#[test]
fn ino_sketch_extracts_setup_and_loop() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let r = run(
        &root,
        &[(
            "sketch.ino",
            "int ledPin = 13;\n\nvoid setup() {\n  pinMode(ledPin, OUTPUT);\n}\n\nvoid loop() {\n  digitalWrite(ledPin, HIGH);\n  delay(1000);\n}\n",
        )],
    );
    let labels: Vec<&str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["label"].as_str())
        .collect();
    assert!(
        labels.contains(&"setup()") && labels.contains(&"loop()"),
        "{labels:?}"
    );
}

#[test]
fn ino_sketch_resolves_calls_to_a_sibling_header() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let r = run(
        &root,
        &[
            ("blink.h", "void blink(int pin);\n"),
            (
                "blink.cpp",
                "#include \"blink.h\"\nvoid blink(int pin) {}\n",
            ),
            (
                "sketch.ino",
                "#include \"blink.h\"\nvoid setup() {\n  blink(13);\n}\nvoid loop() {}\n",
            ),
        ],
    );
    let blink_def = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["label"] == "blink()"
                && n["source_file"]
                    .as_str()
                    .is_some_and(|f| f.contains("blink.cpp"))
        })
        .expect("blink() in blink.cpp");
    let targets: Vec<&Value> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| &e["target"])
        .collect();
    assert!(targets.contains(&&blink_def["id"]), "{targets:?}");
}
