// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_construction_constructor_calls.py,
// tests/test_php_object_creation.py, tests/test_ts_new_expression_calls.py
//! A construction in Python, JavaScript, TypeScript, PHP or Ruby ends on the
//! constructor of the class when it has one, else on the class.
mod compat133;
use compat133::*;
use serde_json::Value;

/// One case per language: the file, a class `Box` with a constructor that
/// calls `check`, built by `make`; the constructor's label; the same file
/// without the constructor.
const CASES: [(&str, &str, &str, &str); 5] = [
    (
        "box.py",
        "def check(v):\n    return v\n\nclass Box:\n    def __init__(self, v):\n        self.v = check(v)\n\ndef make():\n    return Box(1)\n",
        ".__init__()",
        "def check(v):\n    return v\n\nclass Box:\n    pass\n\ndef make():\n    return Box(1)\n",
    ),
    (
        "box.ts",
        "export class Box { constructor(v: number) { this.v = check(v) } }\nfunction check(v: number) { return v }\nexport function make() { return new Box(1) }\n",
        ".constructor()",
        "export class Box { }\nfunction check(v: number) { return v }\nexport function make() { return new Box(1) }\n",
    ),
    (
        "box.js",
        "export class Box { constructor(v) { this.v = check(v) } }\nfunction check(v) { return v }\nexport function make() { return new Box(1) }\n",
        ".constructor()",
        "export class Box { }\nfunction check(v) { return v }\nexport function make() { return new Box(1) }\n",
    ),
    (
        "Box.php",
        "<?php\nclass Box {\n    public $v;\n    public function __construct($v) { $this->v = check($v); }\n}\nfunction check($v) { return $v; }\nfunction make() { return new Box(1); }\n",
        ".__construct()",
        "<?php\nclass Box {\n    public $v;\n}\nfunction check($v) { return $v; }\nfunction make() { return new Box(1); }\n",
    ),
    (
        "Box.rb",
        "def check(v)\n  v\nend\n\nclass Box\n  def initialize(v)\n    @v = check(v)\n  end\nend\n\ndef make\n  Box.new(1)\nend\n",
        ".initialize()",
        "def check(v)\n  v\nend\n\nclass Box\nend\n\ndef make\n  Box.new(1)\nend\n",
    ),
];

#[test]
fn a_construction_ends_on_the_constructor() {
    for (name, body, constructor, _) in CASES {
        let r = run(&[(name, body)]);
        assert!(calls(&r, "make()", constructor), "{name}");
        assert!(!calls(&r, "make()", "Box"), "{name}");
        // The constructor's own call survives, so `check` is reachable from
        // `make`.
        assert!(calls(&r, constructor, "check()"), "{name}");
    }
}

#[test]
fn a_class_without_a_constructor_keeps_the_edge() {
    for (name, _, constructor, bare) in CASES {
        let r = run(&[(name, bare)]);
        assert!(calls(&r, "make()", "Box"), "{name}");
        assert!(!calls(&r, "make()", constructor), "{name}");
    }
}

const MOD: &str = "def helper(v):\n    return v\n\nclass Widget:\n    def __init__(self, v):\n        self.v = helper(v)\n";
const CALLER: &str = "from pkg.mod import Widget\n\ndef run():\n    return Widget(1)\n";

#[test]
fn a_construction_ends_on_the_constructor_in_another_file() {
    let r = run(&[
        ("caller.py", CALLER),
        ("pkg/__init__.py", ""),
        ("pkg/mod.py", MOD),
    ]);
    assert!(calls(&r, "run()", ".__init__()"));
    assert!(!calls(&r, "run()", "Widget"));
    assert!(calls(&r, ".__init__()", "helper()"));
}

#[test]
fn a_constructor_of_its_own_class_never_calls_itself() {
    let r = run(&[(
        "node.py",
        "class Node:\n    def __init__(self, n):\n        if n > 0:\n            self.child = Node(n - 1)\n\ndef build():\n    return Node(3)\n",
    )]);
    assert!(calls(&r, "build()", ".__init__()"));
    assert!(calls(&r, ".__init__()", "Node"));
    assert!(!calls(&r, ".__init__()", ".__init__()"));
}

// --- PHP (#3115) --------------------------------------------------------------

const FOO: &str = "<?php\nnamespace App;\nclass Foo { public function __construct() {} }\n";
const BAR: &str = "<?php\nnamespace App;\nclass Bar { public function __construct() {} }\n";

#[test]
fn php_new_in_an_assignment() {
    let r = run(&[
        ("Foo.php", FOO),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n    public function run(): void { $a = new Foo(); }\n}\n",
        ),
    ]);
    assert!(calls(&r, ".run()", ".__construct()"));
    assert!(!calls(&r, ".run()", "Foo"));
}

#[test]
fn php_new_as_an_argument() {
    let r = run(&[
        ("Bar.php", BAR),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n    public function run($bus): void { $bus->dispatch(new Bar(2)); }\n}\n",
        ),
    ]);
    assert!(calls(&r, ".run()", ".__construct()"));
    assert!(!calls(&r, ".run()", "Bar"));
}

#[test]
fn php_qualified_new_names_the_last_segment() {
    let r = run(&[
        ("Bar.php", BAR),
        (
            "Caller.php",
            "<?php\nclass Caller {\n    public function run(): void { $b = new \\App\\Bar(); }\n}\n",
        ),
    ]);
    assert!(calls(&r, ".run()", ".__construct()"));
    assert!(!calls(&r, ".run()", "Bar"));
}

#[test]
fn php_dynamic_and_self_construction_give_no_class() {
    let r = run(&[(
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n    public function a($cls) { return new $cls(); }\n    public function b() { return new self(); }\n    public function c() { return new static(); }\n}\n",
    )]);
    let labels = all_labels(&r);
    assert!(
        !pairs(&r, "calls")
            .iter()
            .any(|(_, t)| ["self", "static", "$cls"].contains(&t.as_str()))
    );
    assert!(!labels.iter().any(|l| l == "self" || l == "static"));
}

#[test]
fn php_static_call_ends_on_the_method() {
    let r = run(&[
        (
            "Baz.php",
            "<?php\nnamespace App;\nclass Baz {\n    public static function create(): self { return new self(); }\n}\n",
        ),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n    public function run() { return Baz::create(); }\n}\n",
        ),
    ]);
    assert!(calls(&r, ".run()", ".create()"));
    assert!(!calls(&r, ".run()", "Baz"));
}

#[test]
fn php_dispatcher_reaches_the_command_of_another_file() {
    let r = run(&[
        (
            "Command/AttachRecord.php",
            "<?php\nnamespace App\\Command;\nclass AttachRecord { public function __construct(public int $id) {} }\n",
        ),
        (
            "Controller/Records.php",
            "<?php\nnamespace App\\Controller;\nuse App\\Command\\AttachRecord;\nclass Records {\n    public function attach($bus): void { $bus->dispatch(new AttachRecord(7)); }\n}\n",
        ),
    ]);
    assert!(calls(&r, ".attach()", ".__construct()"));
    assert!(!calls(&r, ".attach()", "AttachRecord"));
}

// --- JavaScript and TypeScript (#3116) ----------------------------------------

#[test]
fn ts_new_in_one_file() {
    let r = run(&[(
        "main.ts",
        "class Foo {\n  constructor(x: number) {}\n}\nfunction caller() {\n  const x = new Foo(1);\n}\n",
    )]);
    assert!(calls(&r, "caller()", ".constructor()"));
    assert!(!calls(&r, "caller()", "Foo"));
}

#[test]
fn ts_new_of_a_class_in_another_file() {
    let r = run(&[
        ("foo.ts", "export class Foo {}\n"),
        (
            "caller.ts",
            "import { Foo } from \"./foo\";\nexport function caller() {\n  const x = new Foo();\n}\n",
        ),
    ]);
    assert!(calls(&r, "caller()", "Foo"));
    let cross = edges(&r)
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && e["source"].as_str().unwrap().contains("caller")
                && e["target"].as_str().unwrap().to_lowercase().contains("foo")
        })
        .count();
    assert_eq!(cross, 1);
}

#[test]
fn js_and_tsx_new_of_a_class_without_a_constructor() {
    let js = run(&[(
        "app.js",
        "class Service {}\nfunction init() {\n  const s = new Service();\n}\n",
    )]);
    assert!(calls(&js, "init()", "Service"));
    let tsx = run(&[(
        "comp.tsx",
        "class Widget {}\nfunction App() {\n  const w = new Widget();\n  return <div>{w}</div>;\n}\n",
    )]);
    assert!(calls(&tsx, "App()", "Widget"));
}

#[test]
fn ts_new_of_a_member_is_a_member_call() {
    let corpus = Corpus::new();
    let path = corpus.write(
        "member.ts",
        "function caller() {\n  const s = new pkg.Foo();\n}\n",
    );
    let r = graphicle::extract::extract_file(&path, None);
    assert!(
        r["raw_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["callee"] == "Foo"
                && c["is_member_call"] == Value::Bool(true)
                && c["receiver"] == "pkg")
    );
}

// --- An incremental run equals a full build -----------------------------------

/// Per language: the class's file with its constructor, without it, and a
/// file that constructs the class.
const SPLIT: [(&str, &str, &str, &str, &str, &str); 5] = [
    (
        "shapes.py",
        "class Box:\n    def __init__(self, v):\n        self.v = v\n",
        "class Box:\n    pass\n",
        "use.py",
        "from shapes import Box\n\ndef make():\n    return Box(1)\n",
        ".__init__()",
    ),
    (
        "shapes.ts",
        "export class Box {\n  constructor(v: number) {}\n}\n",
        "export class Box {\n}\n",
        "use.ts",
        "import { Box } from './shapes';\nexport function make() { return new Box(1) }\n",
        ".constructor()",
    ),
    (
        "shapes.js",
        "export class Box {\n  constructor(v) {}\n}\n",
        "export class Box {\n}\n",
        "use.js",
        "import { Box } from './shapes.js';\nexport function make() { return new Box(1) }\n",
        ".constructor()",
    ),
    (
        "Box.php",
        "<?php\nclass Box {\n    public function __construct($v) {}\n}\n",
        "<?php\nclass Box {\n}\n",
        "use.php",
        "<?php\nfunction make() { return new Box(1); }\n",
        ".__construct()",
    ),
    (
        "box.rb",
        "class Box\n  def initialize(v)\n  end\nend\n",
        "class Box\nend\n",
        "use.rb",
        "require_relative 'box'\n\ndef make\n  Box.new(1)\nend\n",
        ".initialize()",
    ),
];

fn ends(shape: &Shape, name: &str) -> Vec<String> {
    let caller = |s: &str| s.ends_with("_make");
    let found: Vec<String> = shape
        .1
        .iter()
        .filter(|(s, _, relation, _)| relation == "calls" && caller(s))
        .map(|(_, t, _, _)| t.clone())
        .collect();
    assert_eq!(found.len(), 1, "{name}: {found:?}");
    found
}

#[test]
fn an_edited_caller_finds_the_constructor_of_an_unchanged_class() {
    for (class_file, with, _, caller_file, caller, constructor) in SPLIT {
        let edited = format!("{caller}\n\n");
        let shape = matches_full_build(
            &[(class_file, with), (caller_file, caller)],
            &[&[(caller_file, Some(edited.as_str()))]],
        );
        let name = constructor.trim_matches(['.', '(', ')', '_']);
        assert!(
            ends(&shape, class_file)[0].contains(name),
            "{class_file}: {shape:?}"
        );
    }
}

#[test]
fn a_constructor_added_or_removed_moves_the_calls_of_unchanged_files() {
    for (class_file, with, without, caller_file, caller, constructor) in SPLIT {
        let name = constructor.trim_matches(['.', '(', ')', '_']);
        let added = matches_full_build(
            &[(class_file, without), (caller_file, caller)],
            &[&[(class_file, Some(with))]],
        );
        assert!(
            ends(&added, class_file)[0].contains(name),
            "{class_file}: {added:?}"
        );
        let removed = matches_full_build(
            &[(class_file, with), (caller_file, caller)],
            &[&[(class_file, Some(without))]],
        );
        assert!(
            !ends(&removed, class_file)[0].contains(name),
            "{class_file}: {removed:?}"
        );
    }
}
