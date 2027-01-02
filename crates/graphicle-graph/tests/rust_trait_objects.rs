//! Rust calls on a trait object (#133): `agent.ready()` with
//! `agent: &dyn Agent` binds the trait's method, in the trait's file and from
//! any other, and never the method of one `impl`.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// `(caller, owner of the callee, callee)` of every `calls` edge.
type Calls = BTreeSet<(String, String, String)>;

fn read(graph: &Value, edges: &str) -> Calls {
    let edges = graph[edges].as_array().unwrap();
    let label = |id: &Value| {
        let nodes = graph["nodes"].as_array().unwrap();
        let node = nodes.iter().find(|n| n["id"] == *id).unwrap();
        let label = node["label"].as_str().unwrap();
        label.trim_matches(['.', '(', ')']).to_string()
    };
    let owner = |id: &Value| {
        let method = |e: &&Value| e["relation"] == "method" && e["target"] == *id;
        let edge = edges.iter().find(method);
        edge.map_or(String::new(), |e| label(&e["source"]))
    };
    edges
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let target = &e["target"];
            (label(&e["source"]), owner(target), label(target))
        })
        .collect()
}
fn calls(files: &[(&str, &str)]) -> Calls {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths: Vec<PathBuf> = vec![];
    for (rel, text) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        if rel.ends_with(".rs") {
            paths.push(path);
        }
    }
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    read(&result, "edges")
}
fn expect(found: &Calls, wanted: &[(&str, &str, &str)]) {
    let wanted: Calls = wanted
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
    assert_eq!(*found, wanted);
}
/// Each of `callers` calls `ready` of the trait `Agent`, and nothing else
/// is called.
fn expect_ready(found: &Calls, callers: &[&str]) {
    let wanted = callers.iter().map(|c| (*c, "Agent", "ready"));
    expect(found, &wanted.collect::<Vec<_>>());
}
fn package(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}
const AGENT: &str = "pub trait Agent {\n    fn ready(&self) -> bool;\n    fn run(&self) {}\n}\npub struct One;\nimpl Agent for One {\n    fn ready(&self) -> bool { true }\n}\n";
const TWO: &str = "use crate::agent::Agent;\npub struct Two;\nimpl Agent for Two {\n    fn ready(&self) -> bool { false }\n}\n";

/// A crate with the trait in `agent.rs`, an `impl` there and one beside it,
/// and `user.rs`.
fn with_user(user: &str) -> Calls {
    calls(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "pub mod agent;\npub mod two;\npub mod user;\npub use agent::Agent as _;\n",
        ),
        ("src/agent.rs", AGENT),
        ("src/two.rs", TWO),
        ("src/user.rs", user),
    ])
}

#[test]
fn a_call_in_the_trait_s_file_names_the_trait_not_its_one_impl() {
    let agent = format!("{AGENT}pub fn check(agent: &dyn Agent) -> bool {{ agent.ready() }}\n");
    let found = calls(&[("Cargo.toml", &package("one")), ("src/lib.rs", &agent)]);
    expect_ready(&found, &["check"]);
}

#[test]
fn a_call_from_another_file_or_crate_names_the_trait() {
    let two = package("two") + "[dependencies]\none = { path = \"../one\" }\n";
    let found = calls(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n"),
        ("one/Cargo.toml", &package("one")),
        (
            "one/src/lib.rs",
            "pub mod agent;\npub mod two;\npub mod a;\npub mod b;\npub use agent::Agent;\n",
        ),
        ("one/src/agent.rs", AGENT),
        ("one/src/two.rs", TWO),
        (
            "one/src/a.rs",
            "use crate::agent::Agent;\npub fn named(agent: &dyn Agent) { agent.ready(); }\n",
        ),
        (
            "one/src/b.rs",
            "use crate::agent::*;\npub fn globbed(agent: &mut dyn Agent) { agent.ready(); }\npub fn in_full(agent: &dyn crate::agent::Agent) { agent.ready(); }\n",
        ),
        ("two/Cargo.toml", &two),
        (
            "two/src/lib.rs",
            "use one::Agent;\npub fn exported(agent: &dyn Agent) { agent.ready(); }\n",
        ),
        (
            "two/src/deep.rs",
            "use one::agent::Agent;\npub fn other_crate(agent: &(dyn Agent + Send + Sync)) { agent.ready(); }\n",
        ),
    ]);
    expect_ready(
        &found,
        &["named", "globbed", "in_full", "exported", "other_crate"],
    );
}

#[test]
fn a_trait_object_is_followed_through_what_holds_it() {
    let found = with_user(
        "use crate::agent::Agent;\nuse std::sync::Arc;\npub struct Held { agent: Box<dyn Agent>, count: usize }\npub struct Pair(usize, Arc<dyn Agent + Send>);\nimpl Held {\n    pub fn field(&self) { self.agent.ready(); }\n    pub fn taken(&mut self) { let one = &mut self.agent; one.ready(); }\n}\nimpl Pair {\n    pub fn tuple_field(&self) { self.1.ready(); }\n}\npub fn boxed(agent: Box<dyn Agent>) { agent.ready(); }\npub fn shared(agent: &Arc<dyn Agent>) { agent.as_ref().ready(); }\npub fn typed() { let agent: Box<dyn Agent> = make(); (*agent).ready(); }\npub fn cast(one: crate::agent::One) { let agent = Box::new(one) as Box<dyn Agent>; agent.ready(); }\npub fn closure() { let go = |agent: &dyn Agent| agent.ready(); }\npub fn cloned(agent: Arc<dyn Agent>) {\n    let inner = agent.clone();\n    let other = Arc::clone(&agent);\n    spawn(move || { inner.ready(); });\n}\npub fn cloned_by_name(agent: Arc<dyn Agent>) {\n    let other = Arc::clone(&agent);\n    other.ready();\n}\n",
    );
    expect_ready(
        &found,
        &[
            "field",
            "taken",
            "tuple_field",
            "boxed",
            "shared",
            "typed",
            "cast",
            "closure",
            "cloned",
            "cloned_by_name",
        ],
    );
}

#[test]
fn a_name_bound_again_is_no_trait_object() {
    let found = with_user(
        "use crate::agent::{Agent, One};\npub fn rebound(agent: &dyn Agent) { let agent = other(); agent.ready(); }\npub fn in_a_closure(agent: &dyn Agent) { each(|agent| agent.ready()); }\npub fn in_a_loop(agent: &dyn Agent) { for agent in others() { agent.ready(); } }\npub fn in_an_arm(agent: &dyn Agent) { match other() { Some(agent) => agent.ready(), None => false }; }\npub fn in_a_condition(agent: &dyn Agent) { if let Some(agent) = other() { agent.ready(); } }\npub fn other_type(agent: &dyn Agent, one: One) { one.ready(); }\n",
    );
    expect_ready(&found, &[]);
}

#[test]
fn an_inner_binding_ends_with_its_scope() {
    let found = with_user(
        "use crate::agent::Agent;\npub fn after_a_block(agent: &dyn Agent) { { let agent = other(); } agent.ready(); }\npub fn after_a_closure(agent: &dyn Agent) { each(|agent| 1); agent.ready(); }\npub fn in_its_own_value(agent: &dyn Agent) { let agent = wrap(agent.ready()); }\n",
    );
    expect_ready(
        &found,
        &["after_a_block", "after_a_closure", "in_its_own_value"],
    );
}

#[test]
fn a_supertrait_s_method_and_a_common_name_bind() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "pub mod agent;\npub mod named;\npub mod user;\n",
        ),
        ("src/named.rs", "pub trait Named { fn title(&self); }\n"),
        (
            "src/agent.rs",
            "use crate::named::Named;\npub trait Agent: Named { fn run(&self); }\npub struct One;\nimpl Agent for One { fn run(&self) {} }\nimpl Named for One { fn title(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::agent::Agent;\npub fn above(agent: &dyn Agent) { agent.title(); }\npub fn common(agent: &dyn Agent) { agent.run(); }\n",
        ),
    ]);
    expect(
        &found,
        &[("above", "Named", "title"), ("common", "Agent", "run")],
    );
}

#[test]
fn a_pointer_s_own_method_is_not_the_trait_s() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "use std::sync::Arc;\npub trait Shape { fn clone(&self); fn area(&self); }\npub fn pointer(shape: Arc<dyn Shape>) { shape.clone(); }\npub fn plain(shape: &dyn Shape) { shape.clone(); }\n",
        ),
    ]);
    expect(&found, &[("plain", "Shape", "clone")]);
}

#[test]
fn a_method_written_for_the_trait_object_itself_comes_first() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "pub mod agent;\npub mod user;\n"),
        (
            "src/agent.rs",
            "pub trait Agent { fn ready(&self); }\nimpl dyn Agent { pub fn twice(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::agent::Agent;\npub fn own(agent: &dyn Agent) { agent.twice(); }\n",
        ),
    ]);
    assert_eq!(found.len(), 1, "{found:?}");
    let (caller, _, callee) = found.first().unwrap();
    assert_eq!((caller.as_str(), callee.as_str()), ("own", "twice"));
}

#[test]
fn a_trait_from_outside_the_project_binds_nothing() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        (
            "src/lib.rs",
            "pub mod sink;\nuse std::io::{self, Write};\npub struct Log;\nimpl Write for Log {\n    fn write(&mut self, b: &[u8]) -> io::Result<usize> { Ok(0) }\n    fn flush(&mut self) -> io::Result<()> { Ok(()) }\n}\npub fn by_name(out: &mut dyn Write) { out.flush(); }\npub fn in_full(out: &mut dyn std::io::Write) { out.flush(); }\npub fn by_module(out: &mut dyn io::Write) { out.flush(); }\n",
        ),
        (
            "src/sink.rs",
            "pub trait Write { fn flush(&mut self); }\npub fn own(out: &mut dyn Write) { out.flush(); }\n",
        ),
    ]);
    expect(&found, &[("own", "Write", "flush")]);
}

#[test]
fn two_traits_of_one_name_stay_apart() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod user;\n"),
        (
            "src/a.rs",
            "pub trait Agent { fn first(&self); fn both(&self); }\n",
        ),
        (
            "src/b.rs",
            "pub trait Agent { fn second(&self); fn both(&self); }\n",
        ),
        (
            "src/user.rs",
            "use crate::b::Agent;\npub fn of_b(agent: &dyn Agent) { agent.both(); agent.second(); agent.first(); }\n",
        ),
    ]);
    expect(
        &found,
        &[("of_b", "Agent", "both"), ("of_b", "Agent", "second")],
    );
}

#[test]
fn an_update_of_one_file_keeps_the_trait_s_callers() {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", &package("one"));
    write("src/lib.rs", "pub mod agent;\npub mod user;\n");
    write("src/agent.rs", AGENT);
    let user = "use crate::agent::Agent;\npub struct Held { agent: Box<dyn Agent> }\nimpl Held { pub fn field(&self) { self.agent.ready(); } }\npub fn plain(agent: &dyn Agent) { agent.ready(); }\n";
    write("src/user.rs", user);
    let rebuild = |incremental: bool| {
        let options = graphicle::watch::RebuildOptions {
            incremental,
            acquire_lock: false,
            no_cluster: true,
            ..Default::default()
        };
        assert!(graphicle::watch::rebuild(&root, &options).unwrap().success);
        let text = std::fs::read_to_string(root.join(".graphicle/graph.json")).unwrap();
        let graph: Value = serde_json::from_str(&text).unwrap();
        let edges = if graph.get("links").is_some() {
            "links"
        } else {
            "edges"
        };
        read(&graph, edges)
    };
    expect_ready(&rebuild(false), &["field", "plain"]);
    write("src/user.rs", &format!("{user}// changed\n"));
    expect_ready(&rebuild(true), &["field", "plain"]);
    write("src/agent.rs", &format!("{AGENT}// changed\n"));
    expect_ready(&rebuild(true), &["field", "plain"]);
}

#[test]
fn a_trait_imported_under_another_name_or_written_in_full_binds() {
    let found = calls(&[
        ("Cargo.toml", &package("one")),
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod user;\n"),
        ("src/a.rs", "pub trait Agent { fn ready(&self); }\n"),
        (
            "src/b.rs",
            "pub trait Agent { fn ready(&self); }\npub trait Other { fn ready(&self); }\n",
        ),
        (
            "src/user.rs",
            "use crate::b::Other as Renamed;\npub fn renamed(agent: &dyn Renamed) { agent.ready(); }\npub fn in_full(agent: &dyn crate::a::Agent) { agent.ready(); }\n",
        ),
    ]);
    expect(
        &found,
        &[("in_full", "Agent", "ready"), ("renamed", "Other", "ready")],
    );
}
