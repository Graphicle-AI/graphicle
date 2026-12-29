//! Mirrors upstream `tests/test_scala_member_call_receivers.py` (Graphify
//! 0.9.134, #6338): Scala `x.m()` binds to the method of x's type, not to any
//! `m` in the file.
mod compat133;
use compat133::*;
use graphicle::extractors::{engine::extract_generic, engine_config::config};
use serde_json::Value;
use std::collections::BTreeSet;

type Calls = BTreeSet<(String, String)>;

const TYPES: &str = r#"
class Repo { def save(i: Int): Int = i }
class Other { def save(i: Int): Int = i }
object Util { def save(i: Int): Int = i }
"#;

fn bare(label: &str) -> &str {
    label.trim_matches(|c| "().".contains(c))
}

/// `(caller, callee)` of every call, a method as `Owner.name`.
fn found(r: &Value) -> Calls {
    let owners = owners(r);
    let name = |id: &Value| {
        let id = id.as_str().unwrap();
        let label = label_of(r, id);
        match owners.get(id) {
            Some(owner) => format!("{}.{}", bare(owner), bare(&label)),
            None => bare(&label).to_string(),
        }
    };
    edges(r)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (name(&e["source"]), name(&e["target"])))
        .collect()
}

fn one(code: &str) -> Calls {
    let r = extract_generic(
        std::path::Path::new("app.scala"),
        &config("scala").unwrap(),
        Some(code.as_bytes()),
    );
    assert!(r.get("error").is_none(), "{r}");
    found(&r)
}

fn owned(pairs: &[(&str, &str)]) -> Calls {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn from<'a>(calls: &'a Calls, caller: &str) -> BTreeSet<&'a str> {
    calls
        .iter()
        .filter(|(c, _)| c == caller)
        .map(|(_, t)| t.as_str())
        .collect()
}

#[test]
fn call_binds_to_the_receivers_type() {
    for (member, target) in [
        ("def save(i: Int): Int = repo.save(i)", "Repo.save"),
        ("def run(r: Other): Int = r.save(1)", "Other.save"),
        ("def run(r: => Other): Int = r.save(1)", "Other.save"),
        (
            "def run(): Int = { val r = new Other; r.save(1) }",
            "Other.save",
        ),
        (
            "val r: Other = null; def run(): Int = this.r.save(1)",
            "Other.save",
        ),
        (
            "def r: Other = new Other; def run(): Int = r.save(1)",
            "Other.save",
        ),
        ("def run(): Int = (new Other).save(1)", "Other.save"),
        ("def run(): Int = Util.save(1)", "Util.save"),
        ("def run(): Int = implied.save(1)", "Other.save"),
        ("def run(repo: Other): Int = repo.save(1)", "Other.save"),
        (
            "def run(x: Any): Int = x match { case repo: Other => repo.save(1) }",
            "Other.save",
        ),
        (
            "def run(xs: List[Other]) = xs.map((repo: Other) => repo.save(1))",
            "Other.save",
        ),
    ] {
        let calls = one(&format!(
            "{TYPES}class C(repo: Repo)(implicit val implied: Other) {{ {member} }}\n"
        ));
        let caller = if member.contains("def save") {
            "C.save"
        } else {
            "C.run"
        };
        assert_eq!(from(&calls, caller), BTreeSet::from([target]), "{member}");
    }
}

/// `repo` is a typed parameter of the class, but a nearer untyped one hides it.
#[test]
fn untyped_receiver_gets_no_edge() {
    for body in [
        "{ val repo = find(); repo.save(1) }",
        "xs.map(repo => repo.save(1))",
        "xs.map { repo => val n = 1; repo.save(n) }",
        "xs match { case List(repo) => repo.save(1) }",
        "for (repo <- xs) yield repo.save(1)",
        "{ val (repo, n) = pair; repo.save(n) }",
        "find().save(1)",
    ] {
        let calls = one(&format!(
            "{TYPES}class C(repo: Repo) {{ def save(i: Int): Int = i; def run(xs: List[Other]) = {body} }}\n"
        ));
        assert!(
            !from(&calls, "C.run").iter().any(|t| t.ends_with(".save")),
            "{body}: {calls:?}"
        );
    }
}

#[test]
fn type_from_elsewhere_is_not_the_class_of_that_name() {
    for (receiver, wrapper) in [
        ("java.util.concurrent.Semaphore", "Semaphore"),
        ("A", "Box[A]"),
    ] {
        let calls = one(&format!(
            "class A {{ def go(i: Int): Int = i }}\nclass {wrapper}(x: {receiver}) {{ def go(i: Int): Int = x.go(i) }}\n"
        ));
        assert_eq!(calls, Calls::new(), "{wrapper}");
    }
}

#[test]
fn a_class_nested_elsewhere_is_not_the_imported_one() {
    let calls = one(r#"
import ext.Service
object Fake { class Service { def post(i: Int): Int = i } }
class C(service: Service) {
  def typed(): Int = service.post(1)
  def made(): Int = new Service().post(1)
}
"#);
    assert_eq!(calls, Calls::new());
}

#[test]
fn own_instance_calls_follow_the_class_and_its_bases() {
    let calls = one(r#"
trait Base { def go(i: Int): Int = i }
class Child extends Base { self =>
  def viaThis(): Int = this.go(1)
  def viaSuper(): Int = super.go(1)
  def viaAlias(): Int = self.go(1)
  def viaOuter(): Int = Child.this.go(1)
}
class Unrelated { def go(i: Int): Int = i }
"#);
    let expected: Calls = ["This", "Super", "Alias", "Outer"]
        .iter()
        .map(|how| (format!("Child.via{how}"), "Base.go".to_string()))
        .collect();
    assert_eq!(calls, expected);
}

/// `P` is listed last, but `Q`, which `R` brings in, overrides it.
#[test]
fn inherited_twice_runs_the_override() {
    let calls = one(r#"
trait P { def go(i: Int): Int = i }
trait Q extends P { override def go(i: Int): Int = i }
class R extends Q
class Mix extends R with P {
  def viaThis(): Int = this.go(1)
  def viaSuper(): Int = super.go(1)
}
class C { def typed(m: Mix): Int = m.go(1) }
"#);
    assert_eq!(
        calls,
        owned(&[
            ("Mix.viaThis", "Q.go"),
            ("Mix.viaSuper", "Q.go"),
            ("C.typed", "Q.go")
        ])
    );
}

/// The rightmost trait wins, unless it was already mixed in or only declares
/// the method.
#[test]
fn unrelated_overrides_follow_the_trait_order() {
    for (header, target) in [
        ("class C extends Left with Right", "Right.go"),
        ("class C extends Right with Left", "Left.go"),
        ("class C extends Both with Left", "Right.go"),
        ("class C extends Impl with Declares", "Impl.go"),
    ] {
        let calls = one(&format!(
            r#"
trait Root {{ def go(i: Int): Int = i }}
trait Left extends Root {{ override def go(i: Int): Int = i }}
trait Right extends Root {{ override def go(i: Int): Int = i }}
class Both extends Left with Right
trait Declares {{ def go(i: Int): Int }}
class Impl {{ def go(i: Int): Int = i }}
{header} {{
  def viaThis(): Int = this.go(1)
  def viaSuper(): Int = super.go(1)
}}
"#
        ));
        assert_eq!(
            from(&calls, "C.viaThis"),
            BTreeSet::from([target]),
            "{header}"
        );
        if !header.contains("Declares") {
            assert_eq!(
                from(&calls, "C.viaSuper"),
                BTreeSet::from([target]),
                "{header}"
            );
        }
    }
}

#[test]
fn long_inheritance_chain() {
    let chain: String = (1..1500)
        .map(|i| format!("class C{i} extends C{}\n", i - 1))
        .collect();
    let calls = one(&format!(
        "class C0 {{ def go(i: Int): Int = i }}\n{chain}class C extends C1499 {{ def run(): Int = this.go(1) }}\n"
    ));
    assert_eq!(calls, owned(&[("C.run", "C0.go")]));
}

#[test]
fn inherited_field_hides_an_outer_name() {
    let calls = one(&format!(
        "{TYPES}{}",
        r#"
trait HasRepo { val repo: Other = new Other }
class Outer(repo: Repo) {
  class In extends HasRepo {
    def viaName(): Int = repo.save(1)
    def viaThis(): Int = this.repo.save(1)
  }
}
"#
    ));
    assert_eq!(
        calls,
        owned(&[("In.viaName", "Other.save"), ("In.viaThis", "Other.save")])
    );
}

#[test]
fn super_of_a_named_parent() {
    let calls = one(r#"
class A { def go(i: Int): Int = i }
trait T extends A { override def go(i: Int): Int = i }
class C extends A with T { def run(): Int = super[A].go(1) }
"#);
    assert_eq!(calls, owned(&[("C.run", "A.go")]));
}

#[test]
fn override_this_file_cannot_place_gets_no_edge() {
    for code in [
        // `self` is also an Other, whose override is the one that runs.
        r#"trait Other extends Base { override def go(i: Int): Int = i }
trait C extends Base { self: Other => def run(): Int = self.go(1) }"#,
        "class C { def run(): Int = new Base { override def go(i: Int): Int = 0; val n = this.go(1) }.n }",
    ] {
        let calls = one(&format!(
            "trait Base {{ def go(i: Int): Int = i }}\n{code}\n"
        ));
        assert!(
            !calls.iter().any(|(_, t)| t.ends_with(".go")),
            "{code}: {calls:?}"
        );
    }
}

#[test]
fn real_recursion_keeps_its_self_loop() {
    let calls = one("class C { def go(i: Int): Int = if (i == 0) 0 else this.go(i - 1) }\n");
    assert_eq!(calls, owned(&[("C.go", "C.go")]));
}

#[test]
fn nested_class_construction_is_kept() {
    let calls = one(r#"
object Shapes { case class Circle(r: Int) }
class C { def run() = Shapes.Circle(1) }
"#);
    assert_eq!(calls, owned(&[("C.run", "Circle")]));
}

const SERVICE: &str = "class Service { def post(i: Int): Int = i }\n";
const CONTROLLER: &str = "class Controller(s: Service) { def post(i: Int): Int = s.post(i) }\n";
const UNRELATED: &str = "class Unrelated { def post(i: Int): Int = i }\n";

#[test]
fn receiver_declared_in_another_file_gets_no_wrong_edge() {
    let r = run(&[
        ("Service.scala", SERVICE),
        ("Controller.scala", CONTROLLER),
        ("Unrelated.scala", UNRELATED),
    ]);
    assert_eq!(found(&r), Calls::new());
}

/// Names outside ASCII, and a hierarchy that extends itself, are read.
#[test]
fn unusual_sources_end() {
    let calls = one(&format!(
        "{TYPES}// 漢字 🦀\nclass C(é: Other) {{ def run(): Int = é.save(1) }}\nclass X extends Y {{ def a() = this.b() }}\nclass Y extends X {{ def b() = this.a() }}\n"
    ));
    assert_eq!(from(&calls, "C.run"), BTreeSet::from(["Other.save"]));
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let edited = format!("{CONTROLLER}// edited\n");
    matches_full_build(
        &[
            ("src/Service.scala", SERVICE),
            ("src/Controller.scala", CONTROLLER),
            ("src/Unrelated.scala", UNRELATED),
        ],
        &[
            &[("src/Controller.scala", Some(&edited))],
            &[(
                "src/Service.scala",
                Some("trait Service { def post(i: Int): Int }\n"),
            )],
            &[("src/Unrelated.scala", None)],
        ],
    );
}
