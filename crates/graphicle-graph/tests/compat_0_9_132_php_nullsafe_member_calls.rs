// Adapted from Graphify 0.9.132 (660881de, #6125), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_php_nullsafe_member_calls.py
//! PHP `$obj?->method()` resolves like `$obj->method()`. A member call on
//! any receiver but `$this` goes to the receiver-typed pass, never to a
//! same-named function or method of the file; receivers are typed by their
//! own scope, an untyped private property by its class's assignments, and
//! every rebinding leaves a variable untyped.
mod compat132;
use compat132::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const GREETER: &str = "<?php\nclass Greeter {\n    public function greet(): void {}\n}\n";

fn calls(files: &[(&str, &str)]) -> Vec<(String, String, String)> {
    let c = Corpus::new();
    let result = c.run(files);
    let mut out = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                label_of(&result, e["source"].as_str().unwrap()),
                label_of(&result, e["target"].as_str().unwrap()),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect::<Vec<_>>();
    out.sort();
    out
}

fn app(members: &str, run: &str) -> String {
    format!("<?php\nclass App {{\n{members}    public function run(): void {{ {run} }}\n}}\n")
}

const CASES: &[(&str, &str, &str)] = &[
    (
        "typed property",
        "    private ?Greeter $greeter = null;\n",
        "$this->greeterARROWgreet();",
    ),
    (
        "promoted constructor parameter",
        "    public function __construct(private ?Greeter $greeter) {}\n",
        "$this->greeterARROWgreet();",
    ),
    (
        "nullable parameter",
        "    public function with(?Greeter $g): void { $gARROWgreet(); }\n",
        "",
    ),
    (
        "plain parameter",
        "    public function with(Greeter $g): void { $gARROWgreet(); }\n",
        "",
    ),
    ("local from new", "", "$g = new Greeter(); $gARROWgreet();"),
    (
        "nullsafe property read",
        "    private ?Greeter $greeter = null;\n",
        "$thisARROWgreeter->greet();",
    ),
    (
        "own method",
        "    public function own(): void {}\n",
        "$thisARROWown();",
    ),
    (
        "first-class callable",
        "    private ?Greeter $greeter = null;\n",
        "$f = $this->greeterARROWgreet(...);",
    ),
    (
        "untyped parameter",
        "    public function with($g): void { $gARROWgreet(); }\n",
        "",
    ),
    (
        "union type",
        "    public function with(Greeter|Other $g): void { $gARROWgreet(); }\n",
        "",
    ),
    (
        "longer chain",
        "    public function make(): ?Greeter { return null; }\n",
        "$this->make()ARROWgreet();",
    ),
];

fn case(name: &str, arrow: &str) -> Vec<(String, String, String)> {
    let (_, members, run) = CASES.iter().find(|(n, _, _)| *n == name).unwrap();
    calls(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app(
                &members.replace("ARROW", arrow),
                &run.replace("ARROW", arrow),
            ),
        ),
    ])
}

#[test]
fn nullsafe_call_resolves_like_a_plain_one() {
    for (name, _, _) in CASES {
        assert_eq!(case(name, "?->"), case(name, "->"), "{name}");
    }
}

#[test]
fn a_typed_nullsafe_receiver_reaches_the_method() {
    for (name, caller) in [
        ("typed property", ".run()"),
        ("promoted constructor parameter", ".run()"),
        ("nullable parameter", ".with()"),
        ("plain parameter", ".with()"),
        ("local from new", ".run()"),
        ("nullsafe property read", ".run()"),
        ("first-class callable", ".run()"),
    ] {
        let c = case(name, "?->");
        assert!(
            c.contains(&(caller.into(), ".greet()".into(), "INFERRED".into())),
            "{name}: {c:?}"
        );
    }
}

#[test]
fn an_untyped_nullsafe_receiver_resolves_to_nothing() {
    for name in ["untyped parameter", "union type", "longer chain"] {
        let c = case(name, "?->");
        assert!(!c.iter().any(|(_, t, _)| t == ".greet()"), "{name}: {c:?}");
    }
}

fn bindings(arrow: &str) -> BTreeSet<(String, String)> {
    let c = Corpus::new();
    let src = format!(
        "<?php\nclass Mailer {{}}\nclass SmtpMailer {{}}\nclass Provider {{\n    public function register(): void {{\n        $this->app{arrow}bind(Mailer::class, SmtpMailer::class);\n    }}\n}}\n"
    );
    pairs(&c.run(&[("Provider.php", &src)]), "bound_to")
}

#[test]
fn a_nullsafe_container_binding_links_contract_to_implementation() {
    let nullsafe = bindings("?->");
    assert!(
        nullsafe.contains(&("Mailer".into(), "SmtpMailer".into())),
        "{nullsafe:?}"
    );
    assert_eq!(nullsafe, bindings("->"));
}

const DECORATOR: &str = "<?php\nfunction helper(): void {}\nclass CachedRepo {\n    public function __construct(private ?Repo $inner) {}\n    public function save(): void { $this->innerARROWsave(); }\n    public function other(Repo $r): void { $rARROWsave(); }\n    public function untyped($x): void { $xARROWhelper(); $xARROWown(); }\n    public function own(): void { $thisARROWsave(); }\n}\n";
const REPO: &str = "<?php\nclass Repo {\n    public function save(): void {}\n}\n";

fn file_calls(arrow: &str) -> BTreeSet<(String, String, String)> {
    let c = Corpus::new();
    let result = c.run(&[
        ("Repo.php", REPO),
        ("CachedRepo.php", &DECORATOR.replace("ARROW", arrow)),
    ]);
    let name = |id: &str| {
        let n = nodes(&result).iter().find(|n| n["id"] == id);
        let label = n.and_then(|n| n["label"].as_str()).unwrap_or("");
        let file = n
            .and_then(|n| n["source_file"].as_str())
            .unwrap_or("")
            .replace('\\', "/");
        format!("{label}@{}", file.rsplit('/').next().unwrap_or(""))
    };
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                name(e["source"].as_str().unwrap())
                    .split('@')
                    .next()
                    .unwrap()
                    .to_string(),
                name(e["target"].as_str().unwrap()),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[test]
fn a_delegating_call_reaches_the_receivers_method_not_the_callers() {
    for arrow in ["->", "?->"] {
        let c = file_calls(arrow);
        let t = |a: &str, b: &str, k: &str| (a.to_string(), b.to_string(), k.to_string());
        assert!(
            c.contains(&t(".save()", ".save()@Repo.php", "INFERRED")),
            "{arrow} {c:?}"
        );
        assert!(
            c.contains(&t(".other()", ".save()@Repo.php", "INFERRED")),
            "{arrow} {c:?}"
        );
        assert!(
            !c.iter()
                .any(|(s, t, _)| (s == ".save()" || s == ".other()")
                    && t.ends_with("@CachedRepo.php")),
            "{arrow} {c:?}"
        );
        // An untyped receiver binds to no same-file name.
        assert!(
            !c.iter().any(|(s, _, _)| s == ".untyped()"),
            "{arrow} {c:?}"
        );
        // `$this->m()` still binds in the caller's class.
        assert!(
            c.contains(&t(".own()", ".save()@CachedRepo.php", "EXTRACTED")),
            "{arrow} {c:?}"
        );
    }
}

#[test]
fn a_receiver_with_no_name_binds_to_no_same_file_method() {
    for arrow in ["->", "?->"] {
        let src = format!(
            "<?php\nclass C {{\n    public function save(): void {{}}\n    public function make(): C {{ return $this; }}\n    public function a(): void {{ $this->make(){arrow}save(); }}\n    public function b(array $xs): void {{ $xs[0]{arrow}save(); }}\n}}\n"
        );
        let r = Corpus::new().run(&[("C.php", &src)]);
        let c = pairs(&r, "calls");
        assert!(
            c.contains(&(".a()".into(), ".make()".into())),
            "{arrow} {c:?}"
        );
        assert!(!c.iter().any(|(_, t)| t == ".save()"), "{arrow} {c:?}");
    }
}

/// For each `function NAME` line of `source` (the one-line class targets
/// skipped): the class whose `bar()` the calls on that line reach.
fn bar_owner_by_method(source: &str) -> BTreeMap<String, Option<String>> {
    let r = Corpus::new().run(&[("F.php", source)]);
    let owner: BTreeMap<String, String> = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label_of(&r, e["source"].as_str().unwrap()),
            )
        })
        .collect();
    let lines = source.lines().collect::<Vec<_>>();
    let mut got: BTreeMap<String, Option<String>> = BTreeMap::new();
    let method_of = |text: &str| -> String {
        text.split(" function ")
            .nth(1)
            .unwrap()
            .split('(')
            .next()
            .unwrap()
            .to_string()
    };
    for text in &lines {
        if text.contains(" function ")
            && !text.split(" function ").next().unwrap().contains("class ")
        {
            got.insert(method_of(text), None);
        }
    }
    for e in edges(&r) {
        if e["relation"] == "calls" && label_of(&r, e["target"].as_str().unwrap()) == ".bar()" {
            let line: usize = e["source_location"].as_str().unwrap()[1..].parse().unwrap();
            let method = method_of(lines[line - 1]);
            assert!(got[&method].is_none(), "{method}: two targets");
            got.insert(method, owner.get(e["target"].as_str().unwrap()).cloned());
        }
    }
    got
}

fn expect(items: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
        .collect()
}

const SCOPED: &str = "<?php\nclass Foo { public function bar(): void {} }\nclass Other { public function bar(): void {} }\nclass U {\n    private Foo $g;\n    public function a(Foo $g) { $gARROWbar(); }\n    public function b(Other $g) { $gARROWbar(); }\n    public function c($g) { $gARROWbar(); }\n    public function d() { $this->gARROWbar(); }\n    public function e() { $g = new Other(); $gARROWbar(); }\n    public function f() { $g = new Foo(); $g = new Other(); $gARROWbar(); }\n    public function g(Foo $x) { $x = make(); $xARROWbar(); }\n    public function h(Foo $x) { return fn() => $xARROWbar(); }\n    public function i(Foo $x) { return function () use ($x) { $xARROWbar(); }; }\n    public function j(Foo $x) { return function () { $xARROWbar(); }; }\n    public function k(array $xs) { foreach ($xs as $x) { $xARROWbar(); } }\n    public function l(Other $x, array $xs) { foreach ($xs as $x) {} $xARROWbar(); }\n    public function m() { $this->thisARROWbar(); }\n    public function n() { $This = new Foo(); $ThisARROWbar(); }\n}\n";

#[test]
fn a_receiver_is_typed_by_its_own_scope() {
    for arrow in ["->", "?->"] {
        assert_eq!(
            bar_owner_by_method(&SCOPED.replace("ARROW", arrow)),
            expect(&[
                ("a", Some("Foo")),
                ("b", Some("Other")),
                ("c", None),
                ("d", Some("Foo")),
                ("e", Some("Other")),
                ("f", None),
                ("g", None),
                ("h", Some("Foo")),
                ("i", Some("Foo")),
                ("j", None),
                ("k", None),
                ("l", None),
                ("m", None),
                ("n", Some("Foo")),
            ]),
            "{arrow}"
        );
    }
}

#[test]
fn a_variable_named_like_a_keyword_is_not_the_keyword() {
    for arrow in ["->", "?->"] {
        let src = format!(
            "<?php\nclass Model {{ public function title() {{}} }}\nclass Category extends Model {{\n    public function title() {{}}\n    public function viaLocal(Category $parent) {{ return $parent{arrow}title(); }}\n    public function viaUntyped($static) {{ return $static{arrow}title(); }}\n    public function viaKeyword() {{ return parent::title(); }}\n}}\n"
        );
        let r = Corpus::new().run(&[("Category.php", &src)]);
        let owner: BTreeMap<String, String> = edges(&r)
            .iter()
            .filter(|e| e["relation"] == "method")
            .map(|e| {
                (
                    e["target"].as_str().unwrap().to_string(),
                    label_of(&r, e["source"].as_str().unwrap()),
                )
            })
            .collect();
        let c: BTreeSet<(String, Option<String>, String)> = edges(&r)
            .iter()
            .filter(|e| e["relation"] == "calls")
            .map(|e| {
                (
                    label_of(&r, e["source"].as_str().unwrap()),
                    owner.get(e["target"].as_str().unwrap()).cloned(),
                    e["confidence"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let has = |a: &str, b: &str, k: &str| c.contains(&(a.into(), Some(b.into()), k.into()));
        assert!(has(".viaLocal()", "Category", "INFERRED"), "{arrow} {c:?}");
        assert!(has(".viaKeyword()", "Model", "EXTRACTED"), "{arrow} {c:?}");
        assert!(
            !c.iter().any(|(s, _, _)| s == ".viaUntyped()"),
            "{arrow} {c:?}"
        );
        assert!(
            !c.iter()
                .any(|(s, o, _)| s == ".viaLocal()" && o.as_deref() == Some("Model")),
            "{arrow} {c:?}"
        );
    }
}

const PROPS: &str = "<?php\nclass Foo { public function bar(): void {} }\nclass Other { public function bar(): void {} }\nclass Sub extends Foo {}\nclass P {\n    private $fromParam;\n    private $fromNew;\n    private $twice;\n    private $untyped;\n    private $never;\n    protected $shared;\n    private Foo $declared;\n    public function __construct(Foo $fromParam, $raw) {\n        $this->fromParam = $fromParam;\n        $this->fromNew = new Other();\n        $this->twice = new Foo();\n        $this->untyped = $raw;\n        $this->declared = new Sub();\n        $this->shared = new Foo();\n    }\n    public function reset(): void { $this->twice = new Other(); }\n    public function a() { $this->fromParamARROWbar(); }\n    public function b() { $this->fromNewARROWbar(); }\n    public function c() { $this->twiceARROWbar(); }\n    public function d() { $this->untypedARROWbar(); }\n    public function e() { $this->neverARROWbar(); }\n    public function f() { $this->declaredARROWbar(); }\n    public function g() { $this->sharedARROWbar(); }\n}\n";

#[test]
fn an_untyped_property_is_typed_by_its_class_assignments() {
    for arrow in ["->", "?->"] {
        let got = bar_owner_by_method(&PROPS.replace("ARROW", arrow));
        let want = expect(&[
            ("a", Some("Foo")),
            ("b", Some("Other")),
            ("c", None),
            ("d", None),
            ("e", None),
            ("f", Some("Foo")),
            ("g", None),
        ]);
        for (k, v) in &want {
            assert_eq!(got.get(k), Some(v), "{arrow} {k}: {got:?}");
        }
    }
}

const REBINDS: &str = "<?php\nclass Foo { public function bar(): void {} }\nclass Other { public function bar(): void {} }\nclass R {\n    public function useRebound(Foo $y) { return function () use ($y) { $yARROWbar(); $y = new Other(); }; }\n    public function useKept(Foo $y) { return function () use ($y) { $yARROWbar(); }; }\n    public function refUse(Foo $y) { $f = function () use (&$y) { $y = new Other(); }; $yARROWbar(); }\n    public function caught(Foo $e) { try {} catch (\\Exception $e) {} $eARROWbar(); }\n    public function global1(Foo $x) { global $x; $xARROWbar(); }\n    public function static1() { static $x = null; $x = new Foo(); $xARROWbar(); }\n    public function listed() { $x = new Foo(); [$x] = [1]; $xARROWbar(); }\n    public function concat() { $x = new Foo(); $x .= 'a'; $xARROWbar(); }\n    public function byRef(Foo $x) { $x = &$y; $xARROWbar(); }\n    public function variadic(Foo ...$xs) { $xsARROWbar(); }\n    public function arrowParam(Other $x) { return fn(Foo $x) => $xARROWbar(); }\n}\n";

#[test]
fn every_rebinding_leaves_a_variable_untyped() {
    for arrow in ["->", "?->"] {
        assert_eq!(
            bar_owner_by_method(&REBINDS.replace("ARROW", arrow)),
            expect(&[
                ("useRebound", None),
                ("useKept", Some("Foo")),
                ("refUse", None),
                ("caught", None),
                ("global1", None),
                ("static1", None),
                ("listed", None),
                ("concat", None),
                ("byRef", None),
                ("variadic", None),
                ("arrowParam", Some("Foo")),
            ]),
            "{arrow}"
        );
    }
}

const PROP_WRITES: &str = "<?php\nclass Foo { public function bar(): void {} }\nclass Other { public function bar(): void {} }\ntrait T { public function t(): void {} }\nclass Q {\n    public $pub;\n    private $listed;\n    private $looped;\n    private $foreign;\n    private Foo $p;\n    public function __construct(array $xs, Q $o) { $this->pub = new Foo(); $this->listed = new Foo(); [$this->listed] = [new Other()]; $this->looped = new Foo(); foreach ($xs as $this->looped) {} $this->foreign = new Foo(); $o->foreign = new Other(); }\n    public function a() { $this->pubARROWbar(); }\n    public function b() { $this->listedARROWbar(); }\n    public function c() { $this->loopedARROWbar(); }\n    public function d() { $this->foreignARROWbar(); }\n    public function e() { return new class($this->pARROWbar()) { private Other $p; }; }\n    public function f() { return new class {\n        private Other $p;\n        public function g() { $this->pARROWbar(); }\n    }; }\n}\nclass WithTrait {\n    use T;\n    private $p;\n    public function __construct() { $this->p = new Foo(); }\n    public function h() { $this->pARROWbar(); }\n}\n";

#[test]
fn a_property_any_other_code_can_write_stays_untyped() {
    for arrow in ["->", "?->"] {
        assert_eq!(
            bar_owner_by_method(&PROP_WRITES.replace("ARROW", arrow)),
            expect(&[
                ("t", None),
                ("__construct", None),
                ("a", None),
                ("b", None),
                ("c", None),
                ("d", None),
                ("e", Some("Foo")),
                ("f", None),
                ("g", Some("Other")),
                ("h", None),
            ]),
            "{arrow}"
        );
    }
}

#[test]
fn a_reference_or_computed_property_write_untypes_it() {
    for (extra, typed) in [
        ("", Some("Foo")),
        ("$r = &$this->p; $r = new Other();", None),
        ("$a = [&$this->p]; $a[0] = new Other();", None),
        ("$k = 'p'; $this->$k = new Other();", None),
        ("fill($this->p);", None),
        ("fill(($this->p));", None),
    ] {
        let source = format!(
            "<?php\nclass Foo {{ public function bar(): void {{}} }}\nclass Other {{ public function bar(): void {{}} }}\nclass W {{\n    private $p;\n    public function init() {{ $this->p = new Foo(); {extra} }}\n    public function run() {{ $this->p->bar(); }}\n}}\n"
        );
        assert_eq!(
            bar_owner_by_method(&source),
            expect(&[("init", None), ("run", typed)]),
            "{extra}"
        );
    }
}

#[allow(dead_code)]
fn unused(_: Value) {}
