//! Mirrors the receiver tests for Zig of upstream `tests/test_languages.py`
//! (Graphify 0.9.134, #6315): a method call binds to its receiver's type.
mod compat133;
use compat133::*;
use graphicle::extractors::zig::extract_zig;
use serde_json::Value;
use std::collections::BTreeSet;

const TWO_TYPES: &str = r#"
const std = @import("std");
const other = @import("other.zig");
const Arena = std.heap.ArenaAllocator;

const Parser = struct {
    pub fn init() Parser { return .{}; }
    pub fn deinit(self: *Parser) void { _ = self; }
    pub fn next(self: *Parser) void { _ = self; }
};

const Lexer = struct {
    const Self = @This();
    pub fn init() !Self { return .{}; }
    pub fn deinit(self: *Self) void { _ = self; }
    pub fn reset(self: *Self) void { self.deinit(); }
};
"#;

fn one(source: &str) -> Value {
    let r = extract_zig(&Corpus::new().write("z.zig", source));
    assert!(r.get("error").is_none(), "{r}");
    r
}

/// `Lexer.init()` and `std...init()` both used to bind to `Parser.init`, the
/// first `.init()` in the file, because the receiver was never looked at.
#[test]
fn member_call_binds_to_its_receivers_type() {
    let cases: &[(&str, &[&str])] = &[
        ("fn caller() void { _ = Lexer.init(); }", &["lexer_init"]),
        (
            "fn caller() void { var l = try Lexer.init(); defer l.deinit(); }",
            &["lexer_deinit", "lexer_init"],
        ),
        (
            "fn caller() void { var l: Lexer = .init(); l.deinit(); }",
            &["lexer_deinit", "lexer_init"],
        ),
        (
            "fn caller() void { var l: Lexer = try .init(); }",
            &["lexer_init"],
        ),
        (
            "fn caller() void { var l = Lexer{}; l.deinit(); }",
            &["lexer_deinit"],
        ),
        (
            "fn caller(l: ?*Lexer) void { l.?.deinit(); }",
            &["lexer_deinit"],
        ),
        (
            r#"const L = Lexer;
fn caller() void { _ = L.init(); }"#,
            &["lexer_init"],
        ),
        (
            r#"fn make() Lexer { return .{}; }
fn caller() void { var l = make(); l.deinit(); }"#,
            &["lexer_deinit", "make"],
        ),
        (
            r#"fn get() ?Lexer { return null; }
fn caller() void { var l = get() orelse return; l.deinit(); }"#,
            &["get", "lexer_deinit"],
        ),
        (
            r#"const Pair = struct { p: Parser, l: ?*Lexer };
fn caller(x: *Pair) void { x.l.?.deinit(); }"#,
            &["lexer_deinit"],
        ),
        (
            r#"const Mode = enum { on, off, fn deinit(m: Mode) void { _ = m; } };
fn caller() void { Mode.on.deinit(); }"#,
            &["mode_deinit"],
        ),
        (
            "fn caller() void { { var a = Parser{}; a.deinit(); } { var a = Lexer{}; a.deinit(); } }",
            &["lexer_deinit", "parser_deinit"],
        ),
        (
            "fn caller(x: anytype) void { { var a = Lexer{}; a.deinit(); } if (x) |a| { a.deinit(); } }",
            &["lexer_deinit"],
        ),
        (
            "fn caller(x: anytype) void { if (x) |a| { _ = a; } else { var a = Lexer{}; a.deinit(); } }",
            &["lexer_deinit"],
        ),
        (
            "fn caller(f: *const fn (l: Parser) void, l: *Lexer) void { l.deinit(); }",
            &["lexer_deinit"],
        ),
        (
            "fn caller() void { var a = std.heap.ArenaAllocator.init(x); a.deinit(); }",
            &[],
        ),
        (
            "fn caller() void { var a = Arena.init(x); a.deinit(); }",
            &[],
        ),
        (
            "fn caller(it: *std.mem.TokenIterator) void { it.next(); }",
            &[],
        ),
        ("fn caller() void { _ = other.Thing.init(); }", &[]),
        ("fn caller() void { other.sub.Thing.next(); }", &[]),
        (
            r#"const up = @import("../std.zig");
fn caller() void { var it = up.mem.split(x); it.next(); }"#,
            &[],
        ),
        (
            r#"const Own = struct { it: std.mem.TokenIterator };
fn caller(o: *Own) void { o.it.next(); }"#,
            &[],
        ),
        (
            r#"const Own = struct { gpa: std.mem.Allocator };
fn caller(o: *Own) void { var it = std.io.lines(o.gpa); it.next(); }"#,
            &[],
        ),
        ("fn caller() void { const S = struct {}; S.next(); }", &[]),
        (
            "fn caller(x: anytype) void { x.next(); x.deinit(); }",
            &["parser_next"],
        ),
        (
            r#"fn helper() void {}
fn caller(x: anytype) void { x.helper(); }"#,
            &[],
        ),
        (
            "fn caller(h: *other.Handle) void { h.parser.next(); }",
            &["parser_next"],
        ),
        (
            "fn caller(a: std.mem.Allocator) void { const p = a.create(Parser); p.next(); }",
            &["parser_next"],
        ),
        (
            "fn caller(x: anytype) void { if (x) |v| { v.next(); } else { const v = std.a; } }",
            &["parser_next"],
        ),
        (
            "fn caller() void { const x = .{}; x.next(); }",
            &["parser_next"],
        ),
        (
            "fn caller(f: *const fn (Lexer) void) void { _ = Lexer.init(); }",
            &["lexer_init"],
        ),
    ];
    let mut wrong = Vec::new();
    for (body, expected) in cases {
        let r = one(&format!("{TWO_TYPES}{body}\n"));
        let inits: BTreeSet<&str> = labelled(&r, ".init()")
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(inits.len(), 2, "{body}");
        let caller = id_of(&r, "caller()");
        let prefix = caller.strip_suffix("caller").unwrap();
        let found: BTreeSet<String> = target_ids_from(&r, &caller, "calls")
            .iter()
            .map(|t| t.strip_prefix(prefix).unwrap_or(t).to_string())
            .collect();
        if found != expected.iter().map(|s| s.to_string()).collect() {
            wrong.push(format!(
                "{body}\n  found {found:?}\n  expected {expected:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A dotted call whose receiver type is resolved is EXTRACTED; a call on an
/// unknown receiver bound only because a single type declares the name is a
/// guess, so it is INFERRED.
#[test]
fn unknown_receiver_guess_is_inferred_not_extracted() {
    let r = one(&format!(
        "{TWO_TYPES}fn exact() void {{ var l: Lexer = undefined; l.reset(); }}\n\
         fn guess(x: anytype) void {{ x.next(); }}\n"
    ));
    let confidence = |method: &str| {
        edges(&r)
            .iter()
            .filter(|e| e["relation"] == "calls")
            .filter(|e| e["target"].as_str().unwrap().ends_with(method))
            .map(|e| e["confidence"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(confidence("_reset"), ["EXTRACTED"]);
    assert_eq!(confidence("_next"), ["INFERRED"]);
}

#[test]
fn self_call_binds_to_the_enclosing_type() {
    let calls: Vec<_> = id_pairs(&one(TWO_TYPES), "calls").into_iter().collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].0.ends_with("lexer_reset") && calls[0].1.ends_with("lexer_deinit"));
}

/// A Zig file is itself a struct, usually named with `const Self = @This()`,
/// so `self.x()` reaches the file's own function, not a nested type's `x`.
#[test]
fn file_that_is_a_struct_resolves_self_calls() {
    let path = Corpus::new();
    let r = extract_zig(&path.write(
        "Queue.zig",
        "const Self = @This();\nlexer: Lexer,\n\
         const Lexer = struct { pub fn flush(self: *Lexer) void { _ = self; } };\n\
         pub fn flush(self: *Self) void { _ = self; }\n\
         pub fn a(self: *Self) void { self.flush(); }\n\
         pub fn b(self: *Self) void { self.lexer.flush(); }\n",
    ));
    let calls: BTreeSet<(String, bool)> = id_pairs(&r, "calls")
        .iter()
        .map(|(s, t)| {
            (
                s.rsplit('_').next().unwrap().to_string(),
                t.ends_with("lexer_flush"),
            )
        })
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([("a".into(), false), ("b".into(), true)])
    );
}

/// `A.Inner` and `B.Inner` shared one node, merging their methods. A top-level
/// type keeps the plain id even when a nested one is declared before it.
#[test]
fn same_named_nested_types_stay_apart() {
    let inner = "const Inner = struct { pub fn init() Inner { return .{}; } };\n";
    for top_level in [false, true] {
        let r = one(&format!(
            "const A = struct {{ {inner} pub fn go() void {{ _ = Inner.init(); }} }};\n\
             const B = struct {{ {inner} pub fn go() void {{ _ = Inner.init(); }} }};\n\
             {}fn both() void {{ _ = A.Inner.init(); _ = B.Inner.init(); }}\n",
            if top_level { inner } else { "" }
        ));
        let a_id = id_of(&r, "A");
        let prefix = a_id.strip_suffix('a').unwrap();
        let short = |id: &str| id.strip_prefix(prefix).unwrap_or(id).to_string();
        let ids: BTreeSet<String> = labelled(&r, "Inner")
            .iter()
            .map(|n| short(n["id"].as_str().unwrap()))
            .collect();
        let a = if top_level { "a_inner" } else { "inner" };
        let mut expected = BTreeSet::from([a.to_string(), "b_inner".into()]);
        if top_level {
            expected.insert("inner".into());
        }
        assert_eq!(ids, expected, "top level {top_level}");
        let calls: BTreeSet<(String, String)> = id_pairs(&r, "calls")
            .iter()
            .map(|(s, t)| (short(s), short(t)))
            .collect();
        assert_eq!(
            calls,
            BTreeSet::from([
                ("a_go".into(), format!("{a}_init")),
                ("b_go".into(), "b_inner_init".into()),
                ("both".into(), format!("{a}_init")),
                ("both".into(), "b_inner_init".into()),
            ]),
            "top level {top_level}"
        );
    }
}

#[test]
fn very_long_receiver_chain_keeps_the_rest_of_the_file() {
    let chain: String = (1..1500)
        .map(|i| format!("const v{i} = v{}.x;", i - 1))
        .collect();
    let r = one(&format!(
        "{TWO_TYPES}fn caller(v0: Lexer) void {{ {chain} v1499.deinit(); _ = Lexer.init(); }}\n"
    ));
    let calls = target_ids_from(&r, &id_of(&r, "caller()"), "calls");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls.iter().all(|t| t.ends_with("lexer_init")));
}

#[test]
fn self_referential_bindings_terminate() {
    let chain: String = (0..60)
        .map(|i| format!("const v{i} = std.f(v{0}, v{0}, v{0});", i + 1))
        .collect();
    one(&format!(
        "{TWO_TYPES}const A = B;\nconst B = A;\nfn caller() void {{ A.next(); {chain} v0.next(); }}\n"
    ));
}

/// Characters longer than one byte around a receiver do not break the scan.
#[test]
fn text_outside_ascii_is_read() {
    let r = one(&format!(
        "{TWO_TYPES}// é 漢字 🦀\nfn caller() void {{ const s = \"é🦀\"; _ = s; var l = Lexer{{}}; l.deinit(); }}\n"
    ));
    let calls = target_ids_from(&r, &id_of(&r, "caller()"), "calls");
    assert!(calls.iter().all(|t| t.ends_with("lexer_deinit")) && calls.len() == 1);
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    matches_full_build(
        &[
            ("z.zig", TWO_TYPES),
            (
                "other.zig",
                "const z = @import(\"z.zig\");\npub fn go(x: anytype) void { x.next(); z.Lexer.init(); }\n",
            ),
        ],
        &[
            &[(
                "z.zig",
                Some("pub const Lexer = struct { pub fn init() void {} pub fn next() void {} };\n"),
            )],
            &[("other.zig", Some("pub fn next() void {}\n"))],
        ],
    );
}
