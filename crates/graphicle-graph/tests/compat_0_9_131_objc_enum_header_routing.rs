// Adapted from Graphify 0.9.131 (c9cbeb89, #6114), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_objc_enum_header_routing.py
//! A `.h` holding only Foundation enum typedefs (`NS_ENUM`, `NS_OPTIONS`,
//! `NS_CLOSED_ENUM`) goes to the Objective-C extractor, ahead of the C++
//! markers; a mixed or lookalike header stays C. Annotations between the
//! closing brace and the semicolon keep the members and their lines, and a
//! CR-only source keeps its lines after a directive.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extract::get_extractor;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn write(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn run(root: &Path, paths: &[PathBuf]) -> Value {
    let cache = tempfile::tempdir().unwrap();
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn labels(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn cases(result: &Value) -> BTreeSet<(String, String, String)> {
    let labels = labels(result);
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "case_of")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

#[test]
fn foundation_enum_header_without_other_objc_markers() {
    for mac in ["NS_ENUM", "NS_OPTIONS", "NS_CLOSED_ENUM"] {
        let (_dir, root) = tmp();
        let header = write(
            &root,
            "State.h",
            format!(
                "#ifndef STATE_H\n#define STATE_H\ntypedef {mac}(unsigned, State) {{\n    StateOpen,\n    StateIdle,\n}};\n#endif\n"
            )
            .as_bytes(),
        );
        let result = run(&root, std::slice::from_ref(&header));
        assert_eq!(
            edges(&run(&root, std::slice::from_ref(&header))),
            edges(&result),
            "{mac}"
        );
        let found: BTreeSet<(String, String)> =
            cases(&result).into_iter().map(|(a, b, _)| (a, b)).collect();
        assert_eq!(
            found,
            BTreeSet::from([
                ("State".to_string(), "StateOpen".to_string()),
                ("State".to_string(), "StateIdle".to_string()),
            ]),
            "{mac}"
        );
    }
}

#[test]
fn c_header_stays_c() {
    for text in [
        "/*\ntypedef NS_ENUM(int, State) { Open };\n*/",
        "// typedef NS_ENUM(int, State) { Open };",
        "#define EXAMPLE \"typedef NS_ENUM(int, State) { Open };\"",
        "#define EXAMPLE \\\ntypedef NS_ENUM(int, State) { Open };",
        "typedef NS_ENUM(int, State);",
        "typedef enum { Open } State;",
        "typedef NS_ENUM(int, State) { Open };",
    ] {
        let (_dir, root) = tmp();
        let header = write(
            &root,
            "Api.h",
            format!("{text}\nint api(void);\n").as_bytes(),
        );
        assert_eq!(get_extractor(&header).as_deref(), Some("c"), "{text:?}");
    }
}

#[test]
fn comment_and_directive_do_not_hide_enum() {
    for intro in [
        &b"// The class uses a template\n"[..],
        &b"#pragma once\r"[..],
    ] {
        let (_dir, root) = tmp();
        let mut body = intro.to_vec();
        body.extend_from_slice(b"typedef NS_ENUM(int, State) { Open };\r");
        let header = write(&root, "State.h", &body);
        assert_eq!(get_extractor(&header).as_deref(), Some("objc"), "{intro:?}");
        let result = run(&root, &[header]);
        assert!(
            edges(&result)
                .iter()
                .any(|e| e["relation"] == "case_of" && e["source_location"] == "L2"),
            "{intro:?}"
        );
    }
}

#[test]
fn cpp_header_keeps_its_class() {
    let (_dir, root) = tmp();
    let header = write(
        &root,
        "Api.h",
        b"class Api {};\ntypedef NS_ENUM(int, State) { Open };\n",
    );
    assert_eq!(get_extractor(&header).as_deref(), Some("cpp"));
}

#[test]
fn unterminated_block_comment_in_header_sample() {
    let (_dir, root) = tmp();
    let comment = b"/* ".repeat(4096);
    let typedef = b"typedef NS_ENUM(int, State) { Open };";
    let header = write(
        &root,
        "Api.h",
        &[comment.as_slice(), typedef.as_slice()].concat(),
    );
    assert_eq!(get_extractor(&header).as_deref(), Some("c"));
    // In a folder of its own: while another test's extraction runs in this
    // process, a path read once is served from that run's cache.
    let (_dir, root) = tmp();
    let header = write(
        &root,
        "Api.h",
        &[typedef.as_slice(), comment.as_slice()].concat(),
    );
    assert_eq!(get_extractor(&header).as_deref(), Some("objc"));
}

#[test]
fn cr_only_implementation_keeps_lines_after_import() {
    for suffix in [".m", ".mm"] {
        let (_dir, root) = tmp();
        let source = write(
            &root,
            &format!("Example{suffix}"),
            b"#import \"Example.h\"\r@implementation Example\r- (void)run {}\r@end\r",
        );
        let result = run(&root, &[source]);
        let locations: BTreeMap<String, String> = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["label"].as_str().unwrap_or("").to_string(),
                    n["source_location"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        assert_eq!(locations["Example"], "L2", "{suffix}");
        assert_eq!(locations["-run"], "L3", "{suffix}");
    }
}

#[test]
fn foundation_enum_annotations_keep_members_and_lines() {
    for (wrap, suffix) in [
        (true, ""),
        (false, " API_AVAILABLE(macos(10.10), ios(13.0))"),
        (false, " NS_SWIFT_NAME(SwiftState)"),
        (
            false,
            " /* since */ API_AVAILABLE(macos(11.2.3)) /* name */ NS_SWIFT_NAME(Swift.State)",
        ),
        (true, " API_AVAILABLE(ios(13.0)) NS_SWIFT_NAME(SwiftState)"),
    ] {
        let (_dir, root) = tmp();
        let mut text =
            format!("typedef NS_ENUM(int, State) {{\n    StateOpen,\n    StateIdle\n}}{suffix};\n");
        if wrap {
            text = format!("NS_ASSUME_NONNULL_BEGIN\n{text}NS_ASSUME_NONNULL_END\n");
        }
        let header = write(&root, "State.h", text.as_bytes());
        assert_eq!(
            get_extractor(&header).as_deref(),
            Some("objc"),
            "{suffix:?}"
        );
        let result = run(&root, &[header]);
        let (open, idle) = if wrap { ("L3", "L4") } else { ("L2", "L3") };
        assert_eq!(
            cases(&result),
            BTreeSet::from([
                ("State".into(), "StateOpen".into(), open.into()),
                ("State".into(), "StateIdle".into(), idle.into()),
            ]),
            "{suffix:?}"
        );
    }
}

#[test]
fn annotation_lookalikes_and_mixed_headers_stay_c() {
    for text in [
        "NS_ASSUME_NONNULL_BEGIN_EXTRA\ntypedef NS_ENUM(int, State) { Open };\nNS_ASSUME_NONNULL_END",
        "NS_ASSUME_NONNULL_BEGIN\ntypedef NS_ENUM(int, State) { Open };\nint api(void);\nNS_ASSUME_NONNULL_END",
        "typedef NS_ENUM(int, State) { Open } OTHER_NAME(State);",
        "typedef NS_ENUM(int, State) { Open } API_AVAILABLE(ios(13.0);",
        "typedef NS_ENUM(int, State) { Open } NS_SWIFT_NAME(SwiftState); int api(void);",
    ] {
        let (_dir, root) = tmp();
        let header = write(&root, "Api.h", text.as_bytes());
        assert_eq!(get_extractor(&header).as_deref(), Some("c"), "{text:?}");
    }
}
