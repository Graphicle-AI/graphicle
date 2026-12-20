// Adapted from Graphify 0.9.131 (e0ab4f94, #6104), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_objc_local_selectors.py
//! Objective-C: a message inside one file binds by receiver owner, method
//! kind, selector parts and arity, never by an id suffix, so `init` no
//! longer reaches `tabInit` and a selector mismatch fails closed. A
//! capitalized local shadows a class only inside its own scope, and such a
//! local can still be typed from another file.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let cache = tempfile::tempdir().unwrap();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn edges(result: &Value) -> Vec<&Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .collect()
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

fn calls_with_lines(result: &Value) -> BTreeSet<(String, String, String)> {
    let labels = labels(result);
    edges(result)
        .into_iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn local_messages_use_receiver_and_exact_selector() {
    let result = run(&[(
        "Demo.m",
        "@implementation Guide
+ (id)alloc { return nil; }
- (id)init { return self; }
+ (void)reset {}
- (void)run {}
@end
@implementation Controller
- (void)controllerInit {}
- (void)tabInit {}
- (void)viewDealloc {}
- (void)run {}
- (void)send:(id)x to:(id)y {}
- (void)show {
    id guide = [[Guide alloc] init];
    [self run];
    [Guide reset];
    [self controllerInit];
    [self send:nil to:nil];
}
@end
",
    )]);
    let labels = labels(&result);
    let owners: BTreeMap<String, String> = edges(&result)
        .into_iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                labels[e["source"].as_str().unwrap()].clone(),
            )
        })
        .collect();
    let calls: BTreeSet<(String, String, String)> = edges(&result)
        .into_iter()
        .filter(|e| {
            e["relation"] == "calls" && labels[e["source"].as_str().unwrap()] == "-show"
        })
        .map(|e| {
            let target = e["target"].as_str().unwrap();
            (
                owners[target].clone(),
                labels[target].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected: BTreeSet<(String, String, String)> = [
        ("Guide", "+alloc", "L14"),
        ("Guide", "-init", "L14"),
        ("Guide", "+reset", "L16"),
        ("Controller", "-run", "L15"),
        ("Controller", "-controllerInit", "L17"),
        ("Controller", "-sendto", "L18"),
    ]
    .into_iter()
    .map(|(a, b, c)| (a.into(), b.into(), c.into()))
    .collect();
    assert_eq!(calls, expected);
}

#[test]
fn local_selector_mismatch_cannot_fall_back_to_the_flat_name() {
    let result = run(&[(
        "Other.m",
        "@implementation Other
- (void)run {}
- (void)show {
    [self run:nil];
    [Other run];
    [self Run];
}
@end
",
    )]);
    let found: BTreeSet<String> = labels(&result).into_values().collect();
    assert!(found.contains("-run") && found.contains("-show"), "{found:?}");
    assert!(!edges(&result).iter().any(|e| e["relation"] == "calls"));
}

#[test]
fn local_spelling_does_not_hide_an_exact_header_selector() {
    let result = run(&[
        ("Worker.h", "@interface Worker\n- (void)run;\n@end\n"),
        (
            "Worker.m",
            "#import \"Worker.h\"
@implementation Worker
- (void)r_un {}
- (void)show { [self run]; }
@end
",
        ),
    ]);
    let labels = labels(&result);
    let calls: BTreeSet<(String, String)> = edges(&result)
        .into_iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
            )
        })
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([("-show".to_string(), "-run".to_string())])
    );
}

#[test]
fn local_receiver_shadows_class_only_in_its_scope() {
    let result = run(&[(
        "Demo.m",
        "@implementation Guide
+ (void)run {}
@end
@implementation Worker
- (void)run {}
@end
@implementation Caller
- (void)show {
    {
        Worker *Guide = nil;
        [Guide run];
    }
    [Guide run];
}
- (void)other { [Guide run]; }
@end
",
    )]);
    let expected: BTreeSet<(String, String, String)> = [
        ("-show", "-run", "L11"),
        ("-show", "+run", "L13"),
        ("-other", "+run", "L15"),
    ]
    .into_iter()
    .map(|(a, b, c)| (a.into(), b.into(), c.into()))
    .collect();
    assert_eq!(calls_with_lines(&result), expected);
}

#[test]
fn shadowing_local_can_be_typed_from_another_file() {
    let result = run(&[
        (
            "Demo.m",
            "@implementation Guide
+ (void)run {}
@end
@implementation Caller
- (void)show {
    Worker *Guide = nil;
    [Guide run];
}
@end
",
        ),
        ("Worker.m", "@implementation Worker\n- (void)run {}\n@end\n"),
    ]);
    let labels = labels(&result);
    let targets: Vec<String> = edges(&result)
        .into_iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| labels[e["target"].as_str().unwrap()].clone())
        .collect();
    assert_eq!(targets, vec!["-run".to_string()]);
}
