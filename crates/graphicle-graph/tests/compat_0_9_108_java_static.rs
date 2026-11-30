// Adapted from Graphify 0.9.108 (546ecb5e), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_java_member_calls.py
//! A Java call through a class-qualified static field
//! (`Service.INSTANCE.get()`, `Service.INSTANCE.other().m()`) is typed from
//! the field's declared type (#5149); an instance field read through the
//! class, or a local or parameter named like the class, is not.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;

fn run(files: &[(&str, &str)]) -> (BTreeSet<(String, String)>, Value) {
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
    let result = extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap();
    let calls = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    (calls, result)
}

fn find(result: &Value, label: &str, id_contains: &str) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["id"].as_str().unwrap().contains(id_contains))
        .unwrap_or_else(|| panic!("{label} {id_contains}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn has(calls: &BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    calls.contains(&(a.to_string(), b.to_string()))
}

const SERVICE: &str = "public class Service {\n    public static final Service INSTANCE = new Service();\n    public Helper helper;\n    public String get() { return \"x\"; }\n    public Builder other() { return new Builder(); }\n}\n";
const DECOY: &str = "class Decoy {\n    String get() { return \"d\"; }\n    Decoy other() { return this; }\n    void m() {}\n    void ping() {}\n}\n";

fn static_field(handler: &str) -> Vec<(&str, &str)> {
    vec![
        ("Service.java", SERVICE),
        ("Helper.java", "class Helper { void ping() {} }\n"),
        ("Builder.java", "class Builder { void m() {} }\n"),
        ("Decoy.java", DECOY),
        ("Handler.java", handler),
    ]
}

#[test]
fn class_qualified_static_field_call_resolves_in_the_same_file() {
    let (calls, result) = run(&[(
        "App.java",
        "public class Service {\n    public static final Service INSTANCE = new Service();\n    public Helper helper;\n    public String get() { return \"x\"; }\n}\nclass Helper { void ping() {} }\nclass Decoy { String get() { return \"d\"; } void ping() {} }\nclass Handler {\n    void handle() {\n        Service.INSTANCE.get();\n        Service.helper.ping();\n    }\n}\n",
    )]);
    let handle = find(&result, ".handle()", "handler");
    assert!(has(&calls, &handle, &find(&result, ".get()", "service")));
    assert!(!has(&calls, &handle, &find(&result, ".get()", "decoy")));
    // An instance field is not a class-qualified static field.
    assert!(!has(&calls, &handle, &find(&result, ".ping()", "helper")));
}

#[test]
fn class_qualified_static_field_call_resolves_across_files() {
    let (calls, result) = run(&static_field(
        "class Handler {\n    void handle() { Service.INSTANCE.get(); }\n}\n",
    ));
    let handle = find(&result, ".handle()", "handler");
    assert!(has(&calls, &handle, &find(&result, ".get()", "service")));
    assert!(!has(&calls, &handle, &find(&result, ".get()", "decoy")));
}

#[test]
fn static_field_chain_follows_the_field_type() {
    let (calls, result) = run(&static_field(
        "class Handler {\n    void handle() { Service.INSTANCE.other().m(); }\n}\n",
    ));
    let handle = find(&result, ".handle()", "handler");
    assert!(has(&calls, &handle, &find(&result, ".other()", "service")));
    assert!(has(&calls, &handle, &find(&result, ".m()", "builder")));
    for label in [".other()", ".m()"] {
        assert!(!has(&calls, &handle, &find(&result, label, "decoy")));
    }
}

#[test]
fn local_or_parameter_named_like_a_class_is_not_a_static_receiver() {
    let mut files = static_field(
        "class Handler {\n    void handle() { Service.INSTANCE.get(); }\n    void fromLocal() {\n        AuditLog Service = new AuditLog();\n        Service.charge();\n        Service.INSTANCE.get();\n    }\n    void fromParameter(AuditLog Service) {\n        Service.charge();\n        Service.INSTANCE.get();\n    }\n}\n",
    );
    files.push(("AuditLog.java", "class AuditLog { void charge() {} }\n"));
    let (calls, result) = run(&files);
    let service_get = find(&result, ".get()", "service");
    let audit_charge = find(&result, ".charge()", "auditlog");
    assert!(has(
        &calls,
        &find(&result, ".handle()", "handler"),
        &service_get
    ));
    for caller in ["fromLocal", "fromParameter"] {
        let nid = find(&result, &format!(".{caller}()"), &caller.to_lowercase());
        assert!(has(&calls, &nid, &audit_charge), "{caller}");
        assert!(!has(&calls, &nid, &service_get), "{caller}");
    }
}
