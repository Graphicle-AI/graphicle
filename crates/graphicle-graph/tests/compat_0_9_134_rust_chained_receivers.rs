//! Mirrors the three tests that Graphify 0.9.134 (#6311) added to
//! `tests/test_rust_chained_factory_calls.py`: a chained receiver whose
//! function is a field expression binds by return types, or not at all.
mod compat133;
use compat133::*;
use serde_json::Value;

fn id_with(r: &Value, label: &str, part: &str) -> String {
    labelled(r, label)
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .find(|id| id.contains(part))
        .unwrap()
        .to_string()
}

const CHAINS: &str = r#"pub struct Builder;
pub struct Step;
pub struct Product;
pub struct Other;
pub struct Svc;
pub struct Helper;
pub struct Noise;
impl Builder {
    pub fn new() -> Self { Builder }
    pub fn step(self) -> Step { Step }
    pub fn build(self) -> Product { Product }
}
impl Step {
    pub fn build(self) -> Product { Product }
}
impl Product {
    pub fn run(&self) {}
}
impl Other {
    pub fn run(&self) {}
}
impl Svc {
    pub fn helper(&self) -> Helper { Helper }
    pub fn go(&self) { self.helper().ping(); }
}
impl Helper { pub fn ping(&self) {} }
impl Noise { pub fn ping(&self) {} }
pub fn two_hop() { Builder::new().build().run(); }
pub fn three_hop() { Builder::new().step().build().run(); }
pub fn lit_chain() { Builder {}.build().run(); }
pub fn paren_ref_chain() { (&Builder::new().build()).run(); }
"#;

#[test]
fn multi_hop_and_self_chained_receivers_bind_exact_owner() {
    let r = run(&[("lib.rs", CHAINS)]);
    let run_id = id_with(&r, ".run()", "product");
    for caller in [
        "two_hop()",
        "three_hop()",
        "lit_chain()",
        "paren_ref_chain()",
    ] {
        let runs: Vec<String> = target_ids_from(&r, &id_of(&r, caller), "calls")
            .into_iter()
            .filter(|t| t.contains("run"))
            .collect();
        assert_eq!(runs, [run_id.as_str()], "{caller}");
    }
    let pings: Vec<String> = target_ids_from(&r, &id_of(&r, ".go()"), "calls")
        .into_iter()
        .filter(|t| t.contains("ping"))
        .collect();
    assert_eq!(pings, [id_with(&r, ".ping()", "helper")]);
}

/// When an intermediate call's return type is unknown (`Result::unwrap()`),
/// the outer call must not bind to an unrelated struct's same-named method.
#[test]
fn unresolved_chained_field_receiver_fails_closed() {
    let r = run(&[(
        "lib.rs",
        r#"pub struct Conn;
pub struct Noise;
impl Conn {
    pub fn open() -> Result<Self, ()> { Ok(Conn) }
    pub fn query(&self) {}
}
impl Noise {
    pub fn query(&self) {}
}
pub fn caller() {
    Conn::open().unwrap().query();
}
"#,
    )]);
    assert!(!calls(&r, "caller()", ".query()"));
}

/// `x.f()` can only name a method, never a free `fn f`.
#[test]
fn unresolved_chained_field_receiver_does_not_bind_a_free_function() {
    let r = run(&[(
        "lib.rs",
        r#"pub struct Conn;
impl Conn {
    pub fn open() -> Result<Self, ()> { Ok(Conn) }
}
pub fn query() {}
pub fn caller() {
    Conn::open().unwrap().query();
}
"#,
    )]);
    node(&r, "query()");
    assert!(!calls(&r, "caller()", "query()"));
}

/// A chain is untrusted source: a long one ends, and its calls stay correct.
#[test]
fn a_long_chain_ends() {
    let chain = ".step()".repeat(300);
    let r = run(&[(
        "lib.rs",
        &format!(
            "pub struct A;\npub struct B;\nimpl A {{ pub fn step(self) -> A {{ A }} pub fn end(&self) {{}} }}\n\
             impl B {{ pub fn end(&self) {{}} }}\npub fn go(a: A) {{ A {{}}{chain}.end(); }}\n"
        ),
    )]);
    let ends: Vec<String> = target_ids_from(&r, &id_of(&r, "go()"), "calls")
        .into_iter()
        .filter(|t| t.ends_with("end"))
        .collect();
    assert!(!ends.contains(&id_with(&r, ".end()", "_b_")), "{ends:?}");
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let types = "pub struct Builder;\npub struct Product;\nimpl Builder {\n    pub fn new() -> Self { Builder }\n    pub fn build(self) -> Product { Product }\n}\nimpl Product { pub fn run(&self) {} }\n";
    let user = "use crate::types::Builder;\npub struct Other;\nimpl Other { pub fn run(&self) {} }\npub fn go() { Builder::new().build().run(); }\n";
    matches_full_build(
        &[
            ("src/types.rs", types),
            ("src/user.rs", user),
            ("src/lib.rs", "mod types;\nmod user;\n"),
        ],
        &[
            &[(
                "src/user.rs",
                Some(&format!(
                    "{user}pub fn more() {{ Builder::new().build().run(); }}\n"
                )),
            )],
            &[(
                "src/types.rs",
                Some(
                    "pub struct Builder;\nimpl Builder { pub fn new() -> Self { Builder } pub fn run(&self) {} }\n",
                ),
            )],
            &[("src/types.rs", Some(types)), ("src/user.rs", Some(user))],
            &[("src/user.rs", Some(&format!("{user}// edited\n")))],
        ],
    );
}
