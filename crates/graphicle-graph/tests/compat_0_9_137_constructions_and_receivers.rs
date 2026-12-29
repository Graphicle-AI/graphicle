//! Where the call rules of Graphify 0.9.134 (Ruby receivers, #6319; JavaScript
//! and TypeScript bare calls and calls from a file, #6298 and #6297; inline
//! export aliases, #6314) meet the constructor step of 0.9.137: the receiver
//! keeps its class, the construction ends on the constructor, and an
//! incremental run gives the graph of a full build.
mod compat133;
use compat133::*;

fn has(shape: &Shape, source: &str, target: &str) -> bool {
    shape
        .1
        .iter()
        .any(|(s, t, relation, _)| s == source && t == target && relation == "calls")
}

const SERVICE: &str =
    "class Service\n  def initialize(i)\n    @i = i\n  end\n  def post(i)\n    i\n  end\nend\n";
const CONTROLLER: &str = "class Controller\n  def post(i)\n    s = Service.new(i)\n    s.post(i)\n    @other.post(i)\n  end\nend\n";

#[test]
fn ruby_receiver_keeps_its_class_and_the_construction_its_constructor() {
    let edited = format!("{CONTROLLER}# edited\n");
    let bare = SERVICE.replace("initialize", "arrange");
    let shape = matches_full_build(
        &[("service.rb", SERVICE), ("controller.rb", CONTROLLER)],
        &[
            &[("controller.rb", Some(&edited))],
            &[("service.rb", Some(&bare))],
            &[("service.rb", Some(SERVICE))],
        ],
    );
    assert!(has(
        &shape,
        "controller_controller_post",
        "service_service_initialize"
    ));
    assert!(has(
        &shape,
        "controller_controller_post",
        "service_service_post"
    ));
    assert!(!has(
        &shape,
        "controller_controller_post",
        "service_service"
    ));
    let shape = matches_full_build(
        &[("service.rb", SERVICE), ("controller.rb", CONTROLLER)],
        &[&[("service.rb", Some(&bare))]],
    );
    assert!(has(&shape, "controller_controller_post", "service_service"));
}

/// A closure at the top of a file constructs an imported class: the import
/// stays on the class, the call goes to the constructor.
#[test]
fn js_construction_whose_caller_is_the_file() {
    for ext in ["ts", "js"] {
        let (class, user) = (format!("box.{ext}"), format!("spec.{ext}"));
        let with =
            "export class Box {\n  constructor(v) { this.v = v; }\n  open() { return 1; }\n}\n";
        let without = with.replace("constructor", "arrange");
        let spec = "import { Box } from './box';\nit(\"opens\", () => {\n  new Box(1);\n});\n";
        let edited = format!("{spec}// edited\n");
        let shape = matches_full_build(
            &[(&class, with), (&user, spec)],
            &[
                &[(&user, Some(&edited))],
                &[(&class, Some(&without))],
                &[(&class, Some(with))],
            ],
        );
        assert!(
            has(&shape, "spec", "box_box_constructor"),
            "{ext}: {shape:?}"
        );
        assert!(!has(&shape, "spec", "box_box"), "{ext}: {shape:?}");
        assert!(
            shape
                .1
                .iter()
                .any(|(s, t, r, _)| s == "spec" && t == "box_box" && r == "imports"),
            "{ext}: {shape:?}"
        );
    }
}

/// `export const Shape = Box` has a node of its own: a construction by that
/// name ends there, as upstream, and not on the constructor of `Box`.
#[test]
fn ts_construction_through_an_inline_export_alias() {
    let class = "export class Box {\n  constructor(v: number) {}\n}\n";
    let middle = "import { Box } from \"./box\";\nexport const Shape = Box;\n";
    let user =
        "import { Shape } from \"./middle\";\nexport function make() { return new Shape(1); }\n";
    let edited = format!("{user}// edited\n");
    let shape = matches_full_build(
        &[("box.ts", class), ("middle.ts", middle), ("main.ts", user)],
        &[&[("main.ts", Some(&edited))]],
    );
    assert!(has(&shape, "main_make", "middle_shape"), "{shape:?}");
    assert!(
        !has(&shape, "main_make", "box_box_constructor"),
        "{shape:?}"
    );
}

/// A bare call named like a method stays unbound beside a construction.
#[test]
fn ts_bare_call_beside_a_construction() {
    let r = run(&[(
        "same.ts",
        "export class Http {\n  constructor() {}\n  fetch(u: string) { return u; }\n}\nexport function go() {\n  const h = new Http();\n  h.fetch('/a');\n}\nexport function plain() { return fetch('/b'); }\n",
    )]);
    assert!(calls(&r, "go()", ".constructor()"));
    assert!(calls(&r, "go()", ".fetch()"));
    assert!(!calls(&r, "plain()", ".fetch()"));
}

/// In a statement the parser could not read, a name left inside an error node
/// is linked only when the module defines it, as upstream.
#[test]
fn js_import_with_a_syntax_error_names_no_missing_symbol() {
    let imports = |module: &str, text: &str| {
        let files = [("lib.ts", module), ("user.ts", text)];
        let shape = matches_full_build(&files, &[]);
        let to = |target: &str, relation: &str| {
            shape
                .1
                .iter()
                .any(|(s, t, r, _)| s == "user" && t == target && r == relation)
        };
        (to("lib", "imports_from"), to("lib_v", "imports"))
    };
    let (defines, lacks) = ("export const v = 1;\n", "export const other = 1;\n");
    let good = "import { v } from './lib';\nexport const w = v;\n";
    let bad = "import { v } v './lib';\nexport const w = v;\n";
    assert_eq!(imports(defines, good), (true, true));
    assert_eq!(imports(lacks, good), (true, true));
    assert_eq!(imports(defines, bad), (true, true));
    assert_eq!(imports(lacks, bad), (true, false));
}
