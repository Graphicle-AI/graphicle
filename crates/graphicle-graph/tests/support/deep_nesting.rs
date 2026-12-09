//! Generated deeply nested source files, shared by the depth-limit tests of
//! the library (tests/tree_depth_limit.rs) and of the program
//! (cli/tests/deep_nesting.rs).

/// (file name, text before, opening, innermost, closing, text after):
/// `before + open*n + inner + close*n + after` nests `n` times.
pub type Spec = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

/// Nested brackets, one file per language family: each pair adds one level
/// to the syntax tree.
pub const FAMILIES: &[Spec] = &[
    ("deep.py", "x = ", "(", "1", ")", "\n"),
    ("deep.js", "const x = ", "(", "1", ")", ";\n"),
    ("deep.ts", "const x: number = ", "(", "1", ")", ";\n"),
    ("deep.c", "int x = ", "(", "1", ")", ";\n"),
    ("deep.cpp", "int x = ", "(", "1", ")", ";\n"),
    ("Deep.java", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("Deep.cs", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("deep.go", "package deep\n\nvar x = ", "(", "1", ")", "\n"),
    ("deep.rs", "fn deep() { let _x = ", "(", "1", ")", "; }\n"),
    ("deep.rb", "x = ", "(", "1", ")", "\n"),
    ("deep.php", "<?php\n$x = ", "(", "1", ")", ";\n"),
    ("deep.sh", "", "( ", "true", " )", "\n"),
    ("deep.swift", "let x = ", "(", "1", ")", "\n"),
    (
        "deep.scala",
        "object Deep { val x = ",
        "(",
        "1",
        ")",
        " }\n",
    ),
    ("deep.lua", "local x = ", "(", "1", ")", "\n"),
];

/// Compound nesting in Rust, Go, JavaScript, TypeScript and Python:
/// closures, lambdas, blocks and match arms (switch cases), whose nodes the
/// extractors walk with more work per level than a bracket's. Each step
/// adds one or more tree levels; each file declares a symbol, so an
/// extracted file has a node.
pub const COMPOUND: &[Spec] = &[
    (
        "closures.rs",
        "fn deep() { let _c = ",
        "|| { ",
        "1",
        " }",
        "; }\n",
    ),
    ("blocks.rs", "fn deep() -> u8 { ", "{ ", "1", " }", " }\n"),
    (
        "arms.rs",
        "fn deep(x: u8) -> u8 { ",
        "match x { _ => ",
        "1",
        " }",
        " }\n",
    ),
    (
        "closures.go",
        "package deep\n\nvar x = ",
        "func() int { return ",
        "1",
        " }()",
        "\n",
    ),
    (
        "blocks.go",
        "package deep\n\nfunc deep() {\n",
        "{\n",
        "_ = 1\n",
        "}\n",
        "}\n",
    ),
    (
        "cases.go",
        "package deep\n\nfunc deep(x int) {\n",
        "switch x {\ncase 1:\n",
        "_ = x\n",
        "}\n",
        "}\n",
    ),
    (
        "closures.js",
        "const f = ",
        "function () { return ",
        "1",
        "; }",
        ";\n",
    ),
    (
        "arrows.js",
        "const f = ",
        "() => { return ",
        "1",
        "; }",
        ";\n",
    ),
    (
        "blocks.js",
        "function deep(x) {\n",
        "if (x) {\n",
        "x;\n",
        "}\n",
        "}\n",
    ),
    (
        "closures.ts",
        "const f = ",
        "function (): number { return ",
        "1",
        "; }",
        ";\n",
    ),
    (
        "blocks.ts",
        "function deep(x: number) {\n",
        "if (x) {\n",
        "x;\n",
        "}\n",
        "}\n",
    ),
    (
        "lambdas.py",
        "def deep():\n    return ",
        "lambda: ",
        "1",
        "",
        "\n",
    ),
    (
        "cases.js",
        "function deep(x) {\n",
        "switch (x) { case 1: ",
        "x;",
        " }",
        "\n}\n",
    ),
];

pub fn nested(spec: &Spec, n: usize) -> String {
    let (_, before, open, inner, close, after) = *spec;
    format!(
        "{before}{}{inner}{}{after}",
        open.repeat(n),
        close.repeat(n)
    )
}

/// The grammar of a compound-nesting file.
pub fn compound_language(name: &str) -> tree_sitter::Language {
    let (module, function) = match std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    {
        Some("rs") => ("tree_sitter_rust", ""),
        Some("go") => ("tree_sitter_go", ""),
        Some("py") => ("tree_sitter_python", ""),
        Some("ts") => ("tree_sitter_typescript", "language_typescript"),
        _ => ("tree_sitter_javascript", ""),
    };
    let mut config = graphicle::extractors::models::LanguageConfig::new(module);
    config.ts_language_fn = function.to_string();
    graphicle::extractors::engine_parser::language(&config).unwrap()
}

/// The depth of the syntax tree of the compound `spec` nested `n` times.
pub fn depth_of(spec: &Spec, n: usize) -> usize {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&compound_language(spec.0)).unwrap();
    let tree = parser.parse(nested(spec, n), None).unwrap();
    assert!(!tree.root_node().has_error(), "{}: syntax error", spec.0);
    graphicle::extractors::base::tree_depth(&tree, usize::MAX)
}

/// The most nesting steps of the compound `spec` whose tree is at most
/// `depth` levels deep.
pub fn steps_within(spec: &Spec, depth: usize) -> usize {
    let (mut low, mut high) = (0, depth);
    while low < high {
        let mid = (low + high).div_ceil(2);
        if depth_of(spec, mid) <= depth {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}
