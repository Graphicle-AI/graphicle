// Adapted from Graphify 0.9.132 (ee97ac83, #6084), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_php_closure_enclosing_class.py
//! A PHP closure or arrow function inside a method calls through the
//! method's class: its `self::`, `static::`, `parent::` and `$this` are that
//! class's, unless the closure is static, sits in a trait, or is rebound to
//! another scope (or a use of it cannot be followed).
mod compat132;
use compat132::*;
use std::path::PathBuf;

const OTHER: &str = "<?php\nnamespace App;\n\nfinal class Other\n{\n    public static function helper(int $n): int { return $n; }\n    public function boot(): void {}\n}\n";
const BASE: &str =
    "<?php\nnamespace App;\n\nclass Base\n{\n    public function boot(): void {}\n}\n";

type Call = (String, String, String, String);

fn calls_in(c: &Corpus, files: &[(&str, &str)]) -> Vec<Call> {
    let mut paths: Vec<PathBuf> = c.write_all(files);
    paths.sort();
    let result = c.extract(&paths);
    let where_ = |id: &str| {
        let n = nodes(&result).iter().find(|n| n["id"] == id).unwrap();
        (
            c.rel(n["source_file"].as_str().unwrap_or("")),
            n["label"].as_str().unwrap_or("").to_string(),
        )
    };
    let mut out = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let (a, b) = where_(e["source"].as_str().unwrap());
            let (c2, d) = where_(e["target"].as_str().unwrap());
            (a, b, c2, d)
        })
        .collect::<Vec<_>>();
    out.sort();
    out
}

fn calls(files: &[(&str, &str)]) -> Vec<Call> {
    calls_in(&Corpus::new(), files)
}

fn call(a: &str, b: &str, c: &str, d: &str) -> Call {
    (a.into(), b.into(), c.into(), d.into())
}

fn seeder(body: &str) -> String {
    format!(
        "<?php\nnamespace App;\n\nfinal class Seeder\n{{\n{body}\n    public static function helper(int $n): int {{ return $n; }}\n    public function own(): int {{ return 0; }}\n}}\n"
    )
}

fn child(body: &str) -> String {
    format!("<?php\nnamespace App;\n\nclass Child extends Base\n{{\n{body}}}\n")
}

fn boot() -> Vec<Call> {
    vec![call(
        "src/Child.php",
        "{closure#1}()",
        "src/Base.php",
        ".boot()",
    )]
}

fn helper() -> Vec<Call> {
    vec![call(
        "src/Child.php",
        "{closure#1}()",
        "src/Child.php",
        ".helper()",
    )]
}

#[test]
fn the_issue_repro_links_each_closure_to_the_method() {
    let s = seeder(
        "\n    public function direct(): int { return self::helper(1); }\n    public function viaArrow(): int { return (fn () => self::helper(2))(); }\n    public function viaClosure(): int { return (function () { return self::helper(3); })(); }\n    public function viaArg(): array { return array_map(fn ($n) => self::helper($n), [1]); }\n    public function viaClosureArg(): array { return array_map(function ($n) { return self::helper($n); }, [1]); }\n",
    );
    let mut want = vec![call(
        "src/Seeder.php",
        ".direct()",
        "src/Seeder.php",
        ".helper()",
    )];
    for n in 1..=4 {
        want.push(call(
            "src/Seeder.php",
            &format!("{{closure#{n}}}()"),
            "src/Seeder.php",
            ".helper()",
        ));
    }
    want.sort();
    assert_eq!(
        calls(&[("src/Seeder.php", &s), ("src/Other.php", OTHER)]),
        want
    );
}

#[test]
fn every_receiver_of_the_enclosing_class_resolves() {
    for c in [
        "self::helper(1)",
        "static::helper(1)",
        "$this->own()",
        "Seeder::helper(1)",
    ] {
        let s = seeder(&format!(
            "    public function run(): mixed {{ return (fn () => {c})(); }}\n"
        ));
        let target = if c.contains("own") {
            ".own()"
        } else {
            ".helper()"
        };
        assert_eq!(
            calls(&[("src/Seeder.php", &s), ("src/Other.php", OTHER)]),
            vec![call(
                "src/Seeder.php",
                "{closure#1}()",
                "src/Seeder.php",
                target
            )],
            "{c}"
        );
    }
}

#[test]
fn a_method_inherited_from_another_file_resolves() {
    for c in ["parent::boot()", "$this->boot()"] {
        let ch = child(&format!(
            "    public function run(): void {{ (function () {{ {c}; }})(); }}\n"
        ));
        assert_eq!(
            calls(&[
                ("src/Child.php", &ch),
                ("src/Base.php", BASE),
                ("src/Other.php", OTHER)
            ]),
            boot(),
            "{c}"
        );
    }
}

#[test]
fn a_nested_closure_resolves_through_every_enclosing_closure() {
    let s = seeder(
        "    public function run(): int { return (fn () => (function () { return self::helper(1); })())(); }\n",
    );
    assert_eq!(
        calls(&[("src/Seeder.php", &s)]),
        vec![call(
            "src/Seeder.php",
            "{closure#2}()",
            "src/Seeder.php",
            ".helper()"
        )]
    );
}

#[test]
fn a_static_closure_has_the_class_scope_but_no_this() {
    let ch = child(
        "\n    public static function helper(): void {}\n    public function scoped(): void { (static fn () => self::helper())(); }\n    public function instance(): void { (static function () { $this->boot(); })(); }\n",
    );
    assert_eq!(
        calls(&[("src/Child.php", &ch), ("src/Base.php", BASE)]),
        helper()
    );
}

#[test]
fn a_closure_in_a_static_method_has_no_this() {
    let ch = child(
        "\n    public static function helper(): void {}\n    public static function scoped(): void { (fn () => self::helper())(); }\n    public static function instance(): void { (function () { (fn () => $this->boot())(); })(); }\n",
    );
    assert_eq!(
        calls(&[("src/Child.php", &ch), ("src/Base.php", BASE)]),
        helper()
    );
}

#[test]
fn a_rebound_closure_resolves_only_what_keeps_its_class() {
    let none: Vec<Call> = vec![];
    for (rebound, expected) in [
        (
            "Str::macro('shout', fn () => parent::boot());",
            none.clone(),
        ),
        (
            "$this->builder->macro('shout', function () { return parent::boot(); });",
            none.clone(),
        ),
        (
            "$b = \\Closure::bind(function () { return parent::boot(); }, null, Other::class);",
            none.clone(),
        ),
        (
            "$b = (function () { return parent::boot(); })->bindTo($other, Other::class);",
            none.clone(),
        ),
        (
            "(function () { return parent::boot(); })->call($other);",
            none.clone(),
        ),
        (
            "$b = (fn () => $this->boot())->bindTo($other);",
            none.clone(),
        ),
        (
            "$b = \\Closure::bind(fn () => $this->boot(), $other);",
            none.clone(),
        ),
        (
            "$b = (fn () => static::helper())->bindTo($other);",
            none.clone(),
        ),
        ("$b = (fn () => parent::boot())->bindTo($other);", boot()),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), $other);",
            boot(),
        ),
        ("$b = (fn () => self::helper())->bindTo(null);", helper()),
        (
            "(function () { return parent::boot(); })->bindTo($other, Other::class);",
            boot(),
        ),
        (
            "\\Closure::bind(function () { return parent::boot(); }, null, Other::class);",
            boot(),
        ),
    ] {
        let ch = child(&format!(
            "    public static function helper(): void {{}}\n    public function run(): void {{ {rebound} }}\n"
        ));
        assert_eq!(
            calls(&[
                ("src/Child.php", &ch),
                ("src/Base.php", BASE),
                ("src/Other.php", OTHER)
            ]),
            expected,
            "{rebound}"
        );
    }
}

fn run_body(body: &str, with_o: bool) -> Vec<Call> {
    let sig = if with_o { "run($o)" } else { "run()" };
    let ch = child(&format!("    public function {sig}: void {{ {body} }}\n"));
    calls(&[
        ("src/Child.php", &ch),
        ("src/Base.php", BASE),
        ("src/Other.php", OTHER),
    ])
}

#[test]
fn a_closure_stored_in_a_variable_is_rebound_through_it() {
    let none: Vec<Call> = vec![];
    for (body, expected) in [
        (
            "$fn = fn () => $this->boot(); $b = $fn->bindTo($other);",
            none.clone(),
        ),
        (
            "$fn = function () { return parent::boot(); }; $fn->call($other);",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); Str::macro('shout', $fn);",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $bound = \\Closure::bind($fn, $other, Other::class);",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $bound = \\Closure::bind($fn, $other);",
            boot(),
        ),
        ("$fn = fn () => parent::boot(); $fn();", boot()),
        (
            "$fn = fn () => parent::boot(); $fn->bindTo($other, Other::class); $fn();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $g = function () use ($fn) { $fn->call($this); };",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $g = fn () => $fn->call($this);",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $g = function ($fn) { $fn->call($this); }; $fn();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $g = function () { $fn = null; $fn->call($this); }; $fn();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $g = fn ($fn) => $fn->call($this); $fn();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $b = $fn->bindTo($other, Other::class); $fn();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $b = $fn->bindTo($other, Other::class); array_map($fn, [1]);",
            boot(),
        ),
        (
            "$fn = fn () => $this->boot(); $b = $fn->bindTo($other); $fn->__invoke();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $fn = $fn->bindTo($other, Other::class); $fn();",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $b = $fn->bindTo($other, Other::class); isset($fn); $b();",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); $b = \\Closure::bind($fn, $other, Other::class); $b();",
            none.clone(),
        ),
    ] {
        assert_eq!(run_body(body, false), expected, "{body}");
    }
}

#[test]
fn closure_bind_under_an_imported_alias_is_still_a_rebinding() {
    let ch = "<?php\nnamespace App;\n\nuse Closure as C;\n\nclass Child extends Base\n{\n    public function run(): void { $b = C::bind(function () { return parent::boot(); }, null, Other::class); }\n}\n";
    assert!(
        calls(&[
            ("src/Child.php", ch),
            ("src/Base.php", BASE),
            ("src/Other.php", OTHER)
        ])
        .is_empty()
    );
}

#[test]
fn bare_closure_inside_a_namespace() {
    let none: Vec<Call> = vec![];
    for (head, expected) in [
        ("", boot()),
        ("use Foo\\{Closure};\n", boot()),
        ("use function Closure;\n", boot()),
        ("use Closure;\n", none.clone()),
        ("use \\Closure;\n", none.clone()),
    ] {
        let ch = format!(
            "<?php\nnamespace App;\n\n{head}\nclass Child extends Base\n{{\n    public function run(): void {{ $b = Closure::bind(function () {{ return parent::boot(); }}, null, Other::class); }}\n}}\n"
        );
        assert_eq!(
            calls(&[
                ("src/Child.php", &ch),
                ("src/Base.php", BASE),
                ("src/Other.php", OTHER)
            ]),
            expected,
            "{head}"
        );
    }
}

#[test]
fn bare_closure_outside_a_namespace_is_php_closure() {
    let ch = "<?php\n\nclass Child extends Base\n{\n    public function run(): void { $b = Closure::bind(function () { return parent::boot(); }, null, Other::class); }\n}\n";
    let base = "<?php\n\nclass Base\n{\n    public function boot(): void {}\n}\n";
    assert!(calls(&[("src/Child.php", ch), ("src/Base.php", base)]).is_empty());
}

#[test]
fn a_group_import_alias_is_not_php_closure() {
    let ch = "<?php\nnamespace App;\n\nuse Foo\\{Closure as Z};\n\nclass Child extends Base\n{\n    public function run(): void { $b = Z::bind(function () { return parent::boot(); }, null, Other::class); }\n}\n";
    assert_eq!(
        calls(&[
            ("src/Child.php", ch),
            ("src/Base.php", BASE),
            ("src/Other.php", OTHER)
        ]),
        boot()
    );
}

#[test]
fn the_scope_argument_of_a_rebinding() {
    let none: Vec<Call> = vec![];
    for (body, expected) in [
        (
            "$b = (function () { return parent::boot(); })->bindTo($other, 'static');",
            boot(),
        ),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), $other, \"static\");",
            boot(),
        ),
        (
            "$b = (fn () => $this->boot())->bindTo($other, 'static');",
            none.clone(),
        ),
        (
            "$b = (function () { return parent::boot(); })->bindTo($other, null);",
            none.clone(),
        ),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), $other, null);",
            none.clone(),
        ),
    ] {
        assert_eq!(run_body(body, false), expected, "{body}");
    }
}

#[test]
fn a_closure_whose_path_is_not_followed_resolves_nothing() {
    for body in [
        "$fn = fn () => parent::boot(); $b = $fn?->bindTo($o, Other::class); $b();",
        "$fn = fn () => parent::boot(); $fn?->call($o);",
        "$b?->macro('x', fn () => parent::boot());",
        "macro('x', fn () => parent::boot());",
        "$fn = fn () => parent::boot(); $g = $fn; $g->call($o);",
        "$fn = fn () => parent::boot(); $g = &$fn; $g->call($o);",
        "$a = $fn = fn () => parent::boot(); $a->call($o);",
        "$fn = $o ? fn () => parent::boot() : null; $fn->call($o);",
        "$fn = $o ?? fn () => parent::boot(); $fn->call($o);",
        "[$fn] = [fn () => parent::boot()]; $fn->call($o);",
        "$hs = ['a' => fn () => parent::boot()]; foreach ($hs as $h) { $h->call($o); }",
        "$make = function () use (&$fn) { $fn = fn () => parent::boot(); }; $make(); $fn->call($o);",
        "static $fn; $fn = fn () => parent::boot(); $fn->call($o);",
        "$fn = fn () => parent::boot(); [$fn] = [$fn->bindTo($o, Other::class)]; $fn();",
        "$fn = fn () => parent::boot(); foreach ([$fn->bindTo($o, Other::class)] as $fn) { $fn(); }",
        "$fn = fn () => parent::boot(); $b = $fn->bindTo($o, Other::class); $c = $fn(...); $b();",
        "$b = ($fn = fn () => parent::boot())->bindTo($o, Other::class); $b();",
        "$b = \\Closure::bind(newThis: $o, closure: fn () => parent::boot(), newScope: Other::class); $b();",
        "$b = (fn () => parent::boot())->bindTo(newScope: Other::class, newThis: $o); $b();",
        "$args = [$o, Other::class]; $b = (fn () => parent::boot())->bindTo(...$args); $b();",
        "$b = \\Closure::fromCallable(fn () => parent::boot())->bindTo($o, Other::class); $b();",
    ] {
        assert!(run_body(body, true).is_empty(), "{body}");
    }
}

#[test]
fn scope_arguments_and_harmless_uses() {
    let none: Vec<Call> = vec![];
    for (body, expected) in [
        (
            "$b = (fn () => parent::boot())->bindTo($o, self::class); $b();",
            boot(),
        ),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), $o, __CLASS__); $b();",
            boot(),
        ),
        (
            "$b = (fn () => parent::boot())->bindTo(null, Child::class); $b();",
            boot(),
        ),
        (
            "$fn = fn () => parent::boot(); $b = $fn?->bindTo($o); $b();",
            boot(),
        ),
        (
            "$b = (fn () => parent::boot())->bindTo($o, static::class); $b();",
            none.clone(),
        ),
        (
            "$fn = fn () => parent::boot(); if ($fn !== null && !$fn instanceof \\Closure) {} $fn();",
            boot(),
        ),
    ] {
        assert_eq!(run_body(body, true), expected, "{body}");
    }
}

#[test]
fn a_file_level_route_closure_sharing_a_node() {
    for file_level in [
        "$router->get('/x', fn () => $this->other());",
        "$router->get('/x', function () { return (fn () => $this->other())(); });",
    ] {
        let ch = format!(
            "{}{file_level}\n",
            child("    public function a($r): void { $r->get('/x', fn () => $this->boot()); }\n")
        );
        let base = "<?php\nnamespace App;\n\nclass Base\n{\n    public function boot(): void {}\n    public function other(): void {}\n}\n";
        assert_eq!(
            calls(&[("src/Child.php", &ch), ("src/Base.php", base)]),
            vec![call("src/Child.php", "GET /x()", "src/Base.php", ".boot()")],
            "{file_level}"
        );
    }
}

#[test]
fn closure_in_braced_namespaces() {
    for (head, expected) in [
        ("namespace App { }\nnamespace {\n", vec![]),
        ("namespace Lib { use Closure; }\nnamespace App {\n", boot()),
    ] {
        let ch = format!(
            "<?php\n{head}class Child extends \\App\\Base\n{{\n    public function run(): void {{ $b = Closure::bind(function () {{ return parent::boot(); }}, null, \\App\\Other::class); $b(); }}\n}}\n}}\n"
        );
        assert_eq!(
            calls(&[
                ("src/Child.php", &ch),
                ("src/Base.php", BASE),
                ("src/Other.php", OTHER)
            ]),
            expected,
            "{head}"
        );
    }
}

#[test]
fn another_class_bind_is_not_a_rebinding() {
    let ch = child(
        "    public function run(): void { $b = Binder::bind(function () { return parent::boot(); }, null, Other::class); }\n",
    );
    assert_eq!(
        calls(&[
            ("src/Child.php", &ch),
            ("src/Base.php", BASE),
            ("src/Other.php", OTHER)
        ]),
        boot()
    );
}

#[test]
fn closures_in_same_line_methods_of_two_classes() {
    let two = "<?php\nnamespace App;\n\nclass A extends Base { public function f() { return fn () => parent::boot(); } } class B { public function f() { return fn () => self::helper(); } public static function helper() {} }\n";
    assert_eq!(
        calls(&[("src/Two.php", two), ("src/Base.php", BASE)]),
        vec![
            call("src/Two.php", "{closure#1}()", "src/Base.php", ".boot()"),
            call("src/Two.php", "{closure#2}()", "src/Two.php", ".helper()"),
        ]
    );
}

#[test]
fn route_closures_sharing_one_node() {
    let one = vec![call("src/Child.php", "GET /x()", "src/Base.php", ".boot()")];
    for (methods, expected) in [
        (
            "    public function a($r): void { $r->get('/x', fn () => $this->boot()); $r->get('/x', fn () => $this->boot()); }\n",
            one.clone(),
        ),
        (
            "    public static function a($r): void { $r->get('/x', fn () => $this->boot()); }\n    public function b($r): void { $r->get('/x', fn () => $this->boot()); }\n",
            one.clone(),
        ),
        (
            "    public function b($r): void { $r->get('/x', fn () => $this->boot()); }\n    public static function a($r): void { $r->get('/x', fn () => $this->boot()); }\n",
            one.clone(),
        ),
        (
            "    public static function a($r): void { $r->get('/x', fn () => $this->boot()); } public function b($r): void { $r->get('/x', fn () => $this->boot()); }\n",
            vec![],
        ),
    ] {
        assert_eq!(
            calls(&[("src/Child.php", &child(methods)), ("src/Base.php", BASE)]),
            expected,
            "{methods}"
        );
    }
}

#[test]
fn a_closure_in_a_trait_resolves_nothing() {
    let greets = "<?php\nnamespace App;\n\ntrait Greets\n{\n    public function viaSelf(): string { return (fn () => self::shout())(); }\n    public function viaStatic(): string { return (fn () => static::shout())(); }\n    public function viaParent(): void { (function () { parent::boot(); })(); }\n    public static function shout(): string { return 'T'; }\n}\n";
    let greeter = "<?php\nnamespace App;\n\nfinal class Greeter extends Base\n{\n    use Greets;\n    public static function shout(): string { return 'G'; }\n}\n";
    let c = calls(&[
        ("src/Greets.php", greets),
        ("src/Greeter.php", greeter),
        ("src/Base.php", BASE),
    ]);
    assert!(
        !c.iter().any(|(_, l, _, _)| l.starts_with("{closure")),
        "{c:?}"
    );
}

#[test]
fn a_closure_outside_any_class_still_gets_no_edge() {
    for source in [
        "<?php\nnamespace App;\n\n$top = fn () => self::helper(1);\n",
        "<?php\nnamespace App;\n\nfunction run() { return (fn () => self::helper(1))(); }\n",
    ] {
        assert!(
            calls(&[("src/run.php", source), ("src/Other.php", OTHER)]).is_empty(),
            "{source}"
        );
    }
}

#[test]
fn same_named_files_keep_their_closures_apart() {
    let a = seeder("    public function run(): int { return (fn () => self::helper(1))(); }\n")
        .replace("namespace App;", "namespace App\\A;");
    let b = seeder("    public function run(): int { return (fn () => self::helper(2))(); }\n")
        .replace("namespace App;", "namespace App\\B;");
    assert_eq!(
        calls(&[("a/Seeder.php", &a), ("b/Seeder.php", &b)]),
        vec![
            call("a/Seeder.php", "{closure#1}()", "a/Seeder.php", ".helper()"),
            call("b/Seeder.php", "{closure#1}()", "b/Seeder.php", ".helper()"),
        ]
    );
}

#[test]
fn a_cached_rebuild_keeps_the_closure_edge() {
    let s = seeder("    public function run(): int { return (fn () => self::helper(1))(); }\n");
    let c = Corpus::new();
    let files = [("src/Seeder.php", s.as_str())];
    let first = calls_in(&c, &files);
    assert_eq!(
        first,
        vec![call(
            "src/Seeder.php",
            "{closure#1}()",
            "src/Seeder.php",
            ".helper()"
        )]
    );
    assert_eq!(calls_in(&c, &files), first);
}
