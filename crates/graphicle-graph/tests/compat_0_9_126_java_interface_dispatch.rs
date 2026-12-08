// Adapted from Graphify 0.9.126 (554d23c8, #5323), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_interface_dispatch.py,
// tests/test_csharp_interface_dispatch.py,
// tests/fixtures/java_interface_dispatch/
//! Java member-level interface dispatch: `this.worker.run()` on a field
//! typed with the interface `Worker` resolves to `Worker.run()`, and the
//! Java pass links that method to each implementer's `run()` so a directed
//! walk reaches the class that runs. Confidence falls as the implementer
//! count grows (0.85 / 0.75 / 0.65).
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;

type Pairs = BTreeSet<(String, String)>;

const WORKER: &str = "public interface Worker {\n    void run();\n}\n";
const EMAIL_WORKER: &str = "public class EmailWorker implements Worker {\n    public void run() {\n        send();\n    }\n\n    private void send() {\n    }\n}\n";
const JOB: &str = "public class Job {\n    private final Worker worker;\n\n    public Job(Worker worker) {\n        this.worker = worker;\n    }\n\n    public void execute() {\n        this.worker.run();\n    }\n}\n";

fn fixture() -> Vec<(&'static str, &'static str)> {
    vec![
        ("EmailWorker.java", EMAIL_WORKER),
        ("Job.java", JOB),
        ("Worker.java", WORKER),
    ]
}

fn run(files: &[(&str, &str)]) -> (Pairs, Value) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    paths.sort();
    let r = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let dispatch = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "dispatches_to")
        .map(|e| (s(&e["source"]), s(&e["target"])))
        .collect();
    (dispatch, r)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn edges(r: &Value) -> &Vec<Value> {
    r.get("edges")
        .or_else(|| r.get("links"))
        .and_then(Value::as_array)
        .unwrap()
}

fn find(r: &Value, label: &str, id_contains: &str) -> String {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && s(&n["id"]).contains(id_contains))
        .map(|n| s(&n["id"]))
        .unwrap_or_else(|| panic!("{label} {id_contains}"))
}

fn reachable(r: &Value, start: &str) -> BTreeSet<String> {
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in edges(r) {
        adjacency
            .entry(s(&e["source"]))
            .or_default()
            .push(s(&e["target"]));
    }
    let mut seen = BTreeSet::from([start.to_string()]);
    let mut queue = VecDeque::from([start.to_string()]);
    while let Some(current) = queue.pop_front() {
        for next in adjacency.get(&current).into_iter().flatten() {
            if seen.insert(next.clone()) {
                queue.push_back(next.clone());
            }
        }
    }
    seen
}

fn pairs(items: &[(&str, &str)]) -> Pairs {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn scores(r: &Value) -> BTreeSet<String> {
    edges(r)
        .iter()
        .filter(|e| e["relation"] == "dispatches_to")
        .map(|e| e["confidence_score"].to_string())
        .collect()
}

/// `(signature, node id)` of each `.send` overload declared on `owner`.
fn sends(r: &Value, owner: &str) -> BTreeMap<String, String> {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            s(&n["label"]).starts_with(".send(") && s(&n["id"]).starts_with(&format!("{owner}_"))
        })
        .map(|n| (s(&n["metadata"]["signature"]), s(&n["id"])))
        .collect()
}

#[test]
fn call_through_an_interface_field_reaches_the_implementer() {
    let (dispatch, r) = run(&fixture());
    let requirement = find(&r, ".run()", "worker_worker");
    let concrete = find(&r, ".run()", "emailworker");
    let execute = find(&r, ".execute()", "job");
    assert_eq!(dispatch, pairs(&[(&requirement, &concrete)]));
    let reached = reachable(&r, &execute);
    assert!(reached.contains(&concrete));
    assert!(reached.contains(&find(&r, ".send()", "emailworker")));
}

#[test]
fn dispatch_edge_shape_and_the_call_is_kept() {
    let (_, r) = run(&fixture());
    let edge = edges(&r)
        .iter()
        .find(|e| e["relation"] == "dispatches_to")
        .unwrap();
    assert_eq!(edge["confidence"], "INFERRED");
    assert_eq!(edge["confidence_score"], 0.85);
    assert_eq!(edge["context"], "call");
    assert!(s(&edge["source_file"]).ends_with("EmailWorker.java"));
    let calls: Pairs = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (s(&e["source"]), s(&e["target"])))
        .collect();
    assert!(calls.contains(&(
        find(&r, ".execute()", "job"),
        find(&r, ".run()", "worker_worker")
    )));
}

#[test]
fn two_implementers_both_get_an_edge_at_lower_confidence() {
    let mut files = fixture();
    files.push((
        "SmsWorker.java",
        "public class SmsWorker implements Worker { public void run() { } }\n",
    ));
    let (dispatch, r) = run(&files);
    let requirement = find(&r, ".run()", "worker_worker");
    assert_eq!(
        dispatch,
        pairs(&[
            (&requirement, &find(&r, ".run()", "emailworker")),
            (&requirement, &find(&r, ".run()", "smsworker")),
        ])
    );
    assert_eq!(scores(&r), BTreeSet::from(["0.75".to_string()]));
}

#[test]
fn three_implementers_floor_at_the_weak_inference_tier() {
    let mut files = fixture();
    files.push((
        "SmsWorker.java",
        "public class SmsWorker implements Worker { public void run() { } }\n",
    ));
    files.push((
        "PushWorker.java",
        "public class PushWorker implements Worker { public void run() { } }\n",
    ));
    let (dispatch, r) = run(&files);
    assert_eq!(dispatch.len(), 3);
    assert_eq!(scores(&r), BTreeSet::from(["0.65".to_string()]));
}

#[test]
fn overload_links_only_the_matching_signature() {
    let (dispatch, r) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender implements Sender {\n    public void send(String to) { }\n    public void send(String to, String cc) { }\n}\n",
        ),
    ]);
    let by_line: BTreeMap<String, String> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| s(&n["label"]).starts_with(".send(") && s(&n["id"]).contains("mailsender"))
        .map(|n| (s(&n["source_location"]), s(&n["id"])))
        .collect();
    assert_eq!(by_line.len(), 2);
    assert_eq!(
        dispatch,
        pairs(&[(&find(&r, ".send()", "sender_sender"), &by_line["L2"])])
    );
    assert_eq!(scores(&r), BTreeSet::from(["0.85".to_string()]));
}

#[test]
fn overloads_on_both_sides_pair_one_to_one() {
    let (dispatch, r) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); void send(String to, String cc); }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender implements Sender {\n    public void send(String to) { }\n    public void send(String to, String cc) { }\n}\n",
        ),
    ]);
    let (iface, imp) = (
        sends(&r, "sender_sender"),
        sends(&r, "mailsender_mailsender"),
    );
    assert_eq!(
        dispatch,
        pairs(&[
            (&iface["String"], &imp["String"]),
            (&iface["String,String"], &imp["String,String"]),
        ])
    );
}

#[test]
fn same_arity_overloads_pair_by_parameter_type() {
    let (dispatch, r) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); void send(int n); }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender implements Sender {\n    public void send(String to) { }\n    public void send(int n) { }\n}\n",
        ),
    ]);
    let (iface, imp) = (
        sends(&r, "sender_sender"),
        sends(&r, "mailsender_mailsender"),
    );
    assert_eq!(
        dispatch,
        pairs(&[
            (&iface["String"], &imp["String"]),
            (&iface["int"], &imp["int"])
        ])
    );
}

#[test]
fn an_interface_overload_with_no_implementation_gets_no_edge() {
    let (dispatch, r) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); void send(String to, String cc); }\n",
        ),
        (
            "MailSender.java",
            "public abstract class MailSender implements Sender {\n    public void send(String to) { }\n}\n",
        ),
    ]);
    let (iface, imp) = (
        sends(&r, "sender_sender"),
        sends(&r, "mailsender_mailsender"),
    );
    assert_eq!(dispatch, pairs(&[(&iface["String"], &imp["String"])]));
}

#[test]
fn two_candidates_neither_matching_get_no_edge() {
    let (dispatch, _) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender implements Sender {\n    public void send(Integer n) { }\n    public void send(Long n) { }\n}\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

#[test]
fn a_lone_method_with_another_parameter_count_is_not_linked() {
    // send(String) is inherited from Base; the declared send(int, int) is an
    // overload that does not implement the interface method.
    let (dispatch, _) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); }\n",
        ),
        (
            "Base.java",
            "public class Base { public void send(String to) { } }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender extends Base implements Sender {\n    public void send(int a, int b) { }\n}\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

#[test]
fn a_lone_method_with_the_same_parameter_count_is_linked() {
    // Known limit: with one method on each side only the parameter count is
    // compared.
    let (dispatch, r) = run(&[
        (
            "Sender.java",
            "public interface Sender { void send(String to); }\n",
        ),
        (
            "Base.java",
            "public class Base { public void send(String to) { } }\n",
        ),
        (
            "MailSender.java",
            "public class MailSender extends Base implements Sender {\n    public void send(int n) { }\n}\n",
        ),
    ]);
    let (iface, imp) = (
        sends(&r, "sender_sender"),
        sends(&r, "mailsender_mailsender"),
    );
    assert_eq!(dispatch, pairs(&[(&iface["String"], &imp["int"])]));
}

#[test]
fn constructor_is_not_a_dispatch_target() {
    let (dispatch, r) = run(&[
        ("Worker.java", "public interface Worker { void run(); }\n"),
        (
            "EmailWorker.java",
            "public class EmailWorker implements Worker {\n    public EmailWorker() { }\n    public void run() { }\n}\n",
        ),
    ]);
    assert_eq!(
        dispatch,
        pairs(&[(
            &find(&r, ".run()", "worker_worker"),
            &find(&r, ".run()", "emailworker")
        )])
    );
}

#[test]
fn a_constructor_named_like_the_interface_method_is_not_a_target() {
    // The resolver skips constructors by `kind`, so a Java constructor must
    // carry it.
    let (dispatch, r) = run(&[
        (
            "Starter.java",
            "public interface Starter { void Engine(); }\n",
        ),
        (
            "Engine.java",
            "public class Engine implements Starter { public Engine() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
    let ctor = find(&r, ".Engine()", "engine_engine");
    let node = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == ctor.as_str())
        .unwrap();
    assert_eq!(node["metadata"]["kind"], "constructor");
}

#[test]
fn no_matching_member_produces_no_edge() {
    let (dispatch, _) = run(&[
        ("Worker.java", "public interface Worker { void run(); }\n"),
        (
            "EmailWorker.java",
            "public class EmailWorker implements Worker { public void stop() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

#[test]
fn abstract_base_class_is_out_of_scope() {
    let (dispatch, _) = run(&[
        (
            "Base.java",
            "public abstract class Base { public abstract void run(); }\n",
        ),
        (
            "Impl.java",
            "public class Impl extends Base { public void run() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

#[test]
fn interface_hierarchy_is_not_walked_transitively() {
    let (dispatch, _) = run(&[
        ("Worker.java", "public interface Worker { void run(); }\n"),
        ("Task.java", "public interface Task extends Worker { }\n"),
        (
            "Impl.java",
            "public class Impl implements Task { public void run() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

#[test]
fn an_unoverridden_default_method_is_not_dispatched() {
    let (dispatch, r) = run(&[
        (
            "Worker.java",
            "public interface Worker { default void run() { } void stop(); }\n",
        ),
        (
            "EmailWorker.java",
            "public class EmailWorker implements Worker { public void stop() { } }\n",
        ),
    ]);
    assert_eq!(
        dispatch,
        pairs(&[(
            &find(&r, ".stop()", "worker_worker"),
            &find(&r, ".stop()", "emailworker")
        )])
    );
}

#[test]
fn enum_record_and_generic_implementers_link() {
    let (dispatch, r) = run(&[
        (
            "Worker.java",
            "public interface Worker<T> { void run(T job); }\n",
        ),
        (
            "Mode.java",
            "public enum Mode implements Worker<String> { A; public void run(String job) { } }\n",
        ),
        (
            "Once.java",
            "public record Once(int n) implements Worker<String> { public void run(String job) { } }\n",
        ),
    ]);
    let requirement = find(&r, ".run()", "worker_worker");
    assert_eq!(
        dispatch,
        pairs(&[
            (&requirement, &find(&r, ".run()", "mode_mode")),
            (&requirement, &find(&r, ".run()", "once_once")),
        ])
    );
}

#[test]
fn a_same_named_interface_in_another_language_is_not_linked() {
    for (iface, body) in [
        ("Worker.cs", "public interface Worker { void run(); }\n"),
        ("Worker.kt", "interface Worker { fun run() }\n"),
    ] {
        let (dispatch, _) = run(&[
            (iface, body),
            (
                "EmailWorker.java",
                "public class EmailWorker implements Worker { public void run() { } }\n",
            ),
        ]);
        assert!(dispatch.is_empty(), "{iface}");
    }
}

#[test]
fn a_csharp_implementer_of_a_java_interface_is_not_linked() {
    let (dispatch, _) = run(&[
        ("Worker.java", "public interface Worker { void run(); }\n"),
        (
            "EmailWorker.cs",
            "public class EmailWorker : Worker { public void run() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

const A_WORKER: &str = "package a;\n\npublic interface Worker { void run(); }\n";
const B_WORKER: &str = "package b;\n\npublic interface Worker { void run(); }\n";

#[test]
fn same_simple_name_in_two_packages_links_only_the_imported_one() {
    let (dispatch, r) = run(&[
        ("a/Worker.java", A_WORKER),
        ("b/Worker.java", B_WORKER),
        (
            "c/EmailWorker.java",
            "package c;\n\nimport a.Worker;\n\npublic class EmailWorker implements Worker { public void run() { } }\n",
        ),
    ]);
    assert_eq!(
        dispatch,
        pairs(&[(
            &find(&r, ".run()", "a_worker_worker"),
            &find(&r, ".run()", "c_emailworker")
        )])
    );
}

#[test]
fn a_qualified_implements_clause_is_a_known_limit() {
    let (dispatch, _) = run(&[
        ("a/Worker.java", A_WORKER),
        ("b/Worker.java", B_WORKER),
        (
            "c/EmailWorker.java",
            "package c;\n\npublic class EmailWorker implements a.Worker { public void run() { } }\n",
        ),
    ]);
    assert!(dispatch.is_empty());
}

fn pass_fixture(file: &str) -> (Vec<Value>, Vec<Value>) {
    let nodes = vec![
        json!({"id": "iface", "label": "IR", "source_file": file, "_callable_class": true}),
        json!({"id": "impl", "label": "A", "source_file": file, "_callable_class": true}),
        json!({"id": "iface_m", "label": ".M()", "source_file": file, "_callable": true}),
        json!({"id": "impl_m", "label": ".M()", "source_file": file, "_callable": true}),
    ];
    let edges = vec![
        json!({"source": "impl", "target": "iface", "relation": "implements"}),
        json!({"source": "iface", "target": "iface_m", "relation": "method"}),
        json!({"source": "impl", "target": "impl_m", "relation": "method"}),
    ];
    (nodes, edges)
}

#[test]
fn a_csharp_pair_is_untouched_by_the_java_pass() {
    let (nodes, mut edges) = pass_fixture("a.cs");
    graphicle::java_dispatch::resolve_java_interface_dispatch(&[], &nodes, &mut edges).unwrap();
    assert!(!edges.iter().any(|e| e["relation"] == "dispatches_to"));
}

// Upstream test_csharp_interface_dispatch.py, as changed by 554d23c8: the
// C# pass is gated on .cs; a Java pair is the Java pass's job.
#[test]
fn java_interface_and_implementation_are_untouched_by_the_csharp_pass() {
    let (nodes, mut edges) = pass_fixture("a.java");
    graphicle::csharp_dispatch::resolve_csharp_interface_dispatch(&[], &nodes, &mut edges)
        .unwrap();
    assert!(!edges.iter().any(|e| e["relation"] == "dispatches_to"));
    graphicle::java_dispatch::resolve_java_interface_dispatch(&[], &nodes, &mut edges).unwrap();
    assert!(edges.iter().any(|e| e["relation"] == "dispatches_to"));
}

// Upstream test_mixed_corpus_links_each_pair_within_its_own_language.
#[test]
fn mixed_corpus_links_each_pair_within_its_own_language() {
    let (dispatch, r) = run(&[
        (
            "IReport.cs",
            "public interface IReport { void Build(); }\n",
        ),
        (
            "Report.cs",
            "public class Report : IReport { public void Build() { } }\n",
        ),
        ("IJob.java", "public interface IJob { void run(); }\n"),
        (
            "Job.java",
            "public class Job implements IJob { public void run() { } }\n",
        ),
    ]);
    let files: BTreeMap<String, String> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let file = s(&n["source_file"]);
            let name = file.rsplit(['/', '\\']).next().unwrap_or("").to_string();
            (s(&n["id"]), name)
        })
        .collect();
    let linked: Pairs = dispatch
        .iter()
        .map(|(a, b)| (files[a].clone(), files[b].clone()))
        .collect();
    assert_eq!(
        linked,
        pairs(&[("IReport.cs", "Report.cs"), ("IJob.java", "Job.java")])
    );
}

#[test]
fn java_pass_is_registered_with_the_other_dispatch_passes() {
    graphicle::extract::register_resolvers();
    let names: Vec<String> = graphicle::resolver_registry::registered_resolvers()
        .into_iter()
        .map(|r| r.name)
        .collect();
    let at = |name: &str| names.iter().position(|n| n == name);
    let (Some(members), Some(dispatch)) = (at("java_member_calls"), at("java_interface_dispatch"))
    else {
        panic!("{names:?}");
    };
    assert!(members < dispatch, "{names:?}");
}
