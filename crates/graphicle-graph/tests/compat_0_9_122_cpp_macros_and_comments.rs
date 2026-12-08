// Adapted from Graphify 0.9.122 and 0.9.123 (57100ed1, a6baf263, d48507c9),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_nested_and_cli.py
//! C++ source normalizers: block comments inside `#define` spans (#5551),
//! export macros leading a declaration (#5550), and export-macro blanking
//! kept out of comments and literals (#5581).
use graphicle::extract::extract_file;
use graphicle::extract_languages::normalize_cpp_export_macros;
use graphicle::extractors::cpp_conditional::normalize_directive_comments;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    fn write(&self, name: &str, source: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, source).unwrap();
        path
    }
}

fn extract(path: &Path) -> Value {
    extract_file(path, None)
}

fn parses(result: &Value) -> bool {
    result.get("parse_errors").is_none_or(Value::is_null)
}

/// Labels other than the file node's.
fn labels(result: &Value, file: &str) -> BTreeSet<String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["label"].as_str())
        .filter(|l| *l != file)
        .map(str::to_string)
        .collect()
}

fn edges(result: &Value) -> BTreeSet<(String, String, String)> {
    let label: BTreeMap<&str, &str> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n["label"].as_str()?)))
        .collect();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let name = |k: &str| {
                e[k].as_str()
                    .and_then(|id| label.get(id))
                    .unwrap_or(&"")
                    .to_string()
            };
            (
                name("source"),
                e["relation"].as_str().unwrap_or("").to_string(),
                name("target"),
            )
        })
        .collect()
}

fn splices(source: &[u8]) -> Vec<usize> {
    (0..source.len())
        .filter(|&i| source[i..].starts_with(b"\\\n") || source[i..].starts_with(b"\\\r\n"))
        .collect()
}

// ── 0.9.122: block comments inside #define (#5551) ───────────────────────────

#[test]
fn cpp_directive_block_comment_does_not_hide_following_function() {
    let fx = Fixture::new();
    let source = fx.write(
        "c.hpp",
        b"#define RUN_ONCE(x) \\\n  do { \\\n    run(x); /* the comment */ \\\n  } while(0)\n\
          inline void real_function() {}\n",
    );
    let control = fx.write(
        "control.hpp",
        b"#define RUN_ONCE(x) \\\n  do { \\\n    run(x); \\\n  } while(0)\n\
          inline void real_function() {}\n",
    );
    let result = extract(&source);
    assert!(parses(&result), "{}", result["parse_errors"]);
    assert_eq!(
        labels(&result, "c.hpp"),
        labels(&extract(&control), "control.hpp")
    );
}

#[test]
fn cpp_directive_block_comment_normalization() {
    let cases: &[(&str, &[u8], bool, bool)] = &[
        (
            "continued-macro",
            b"#define R(x) \\\n  do { \\\n    run(x); /* c */ \\\n  } while(0)\ninline void f() {}\n",
            true,
            true,
        ),
        ("object-like", b"#define V 1 /* c */ + 2\ninline void f() {}\n", true, true),
        (
            "digit-separators",
            b"#define V 1'000 /* c */ + 2'000\ninline void f() {}\n",
            true,
            true,
        ),
        (
            "two-comments",
            b"#define R(x) a(x); /* c */ b(x); /* d */ \\\n  e(x)\ninline void f() {}\n",
            true,
            true,
        ),
        (
            "comment-crossing-splice",
            b"#define FOO(x) \\\n  /* long \\\n  comment */ \\\n  body(x)\nvoid f() {}\n",
            true,
            true,
        ),
        (
            "comment-marker-in-string",
            b"#define S \"/* not */\"\ninline void f() {}\n",
            false,
            false,
        ),
        (
            "fake-directives-in-normal-code",
            b"const char *s = \"#define V 1 /* not */\";\n/*\n#define V 1 /* still not a directive\n*/\ninline void f() {}\n",
            false,
            true,
        ),
        (
            "fake-directive-in-raw-string",
            b"const char *raw = R\"tag(\n#define V 1 /* not */\n)tag\";\ninline void f() {}\n",
            false,
            true,
        ),
        ("crlf", b"#define V 1 /* c */ + 2\r\ninline void f() {}\r\n", true, true),
        (
            "indented-directive",
            b"\t  #  define V 1 /* c */ + 2\ninline void f() {}\n",
            true,
            true,
        ),
        (
            "comment-at-directive-end",
            b"#define LAST 1 /* c */\ninline void f() {}\n",
            true,
            true,
        ),
        (
            "comment-before-continuation",
            b"#define FIRST 1 /* c */ \\\n  + 2\ninline void f() {}\n",
            true,
            true,
        ),
        ("line-comment", b"#define LINE 1 // c\ninline void f() {}\n", false, true),
        (
            "block-marker-in-line-comment",
            b"#define X 1 // /* not block */\ninline void f() {}\n",
            false,
            true,
        ),
        (
            "directive-after-splice",
            b"int x = 1 \\\n# define X 2 /* c */\ninline void f() {}\n",
            false,
            false,
        ),
        (
            "conditional-continuation",
            b"#if FLAG /* c */ && \\\n  OTHER\nint value;\n#endif\n",
            false,
            true,
        ),
        ("include-path", b"#include <a/*b*/c.h>\ninline void f() {}\n", false, true),
    ];
    let fx = Fixture::new();
    for (id, source, changed, parse_ok) in cases {
        let normalized = normalize_directive_comments(source);
        assert_eq!(normalized.is_some(), *changed, "{id}");
        let normalized = normalized.unwrap_or_else(|| source.to_vec());
        assert_eq!(normalized != *source, *changed, "{id}");
        assert_eq!(splices(&normalized), splices(source), "{id}");
        let path = fx.write("directive.hpp", source);
        assert_eq!(parses(&extract(&path)), *parse_ok, "{id}");
    }
}

#[test]
fn cpp_directive_comment_normalization_preserves_byte_offsets() {
    let source: &[u8] = b"#define RUN_ONCE(x) \\\r\n\tdo { \\\r\n\t\trun(x); /* the \\\r\n\t\tcomment */ \\\r\n\t} while(0)\r\ninline void real_function() {}\r\n";
    let normalized = normalize_directive_comments(source).unwrap();
    assert_ne!(normalized, source);
    assert_eq!(normalized.len(), source.len());
    let crlf = |s: &[u8]| -> Vec<usize> {
        (0..s.len())
            .filter(|&i| matches!(s[i], b'\r' | b'\n'))
            .collect()
    };
    assert_eq!(crlf(&normalized), crlf(source));
    let spliced = |s: &[u8]| -> Vec<usize> {
        (0..s.len())
            .filter(|&i| s[i..].starts_with(b"\\\r\n"))
            .collect()
    };
    assert_eq!(spliced(&normalized), spliced(source));
    let at = normalized
        .windows(13)
        .position(|w| w == b"real_function")
        .unwrap();
    assert_eq!(normalized[..at].iter().filter(|b| **b == b'\n').count(), 5);
}

// ── 0.9.122: export macros on declarations (#5550) ───────────────────────────

#[test]
fn cpp_export_macro_on_declaration_is_not_a_syntax_error() {
    let fx = Fixture::new();
    for decl in [
        "MYLIB_EXPORT uint64_t compute(int x);\n",
        "extern MYLIB_API int counter;\n",
        "namespace n {\nMYLIB_EXPORT\nuint64_t\ncompute(int x);\n}\n",
    ] {
        let path = fx.write("decl.hpp", decl.as_bytes());
        let result = extract(&path);
        assert!(parses(&result), "{decl}: {}", result["parse_errors"]);
    }
}

#[test]
fn cpp_export_macro_on_definition_adds_no_phantom_node() {
    let fx = Fixture::new();
    let body = "uint64_t helper(int x)\n{\n    return x;\n}\n\nvoid plain() {}\n";
    let b = fx.write("b.cpp", format!("MYLIB_EXPORT {body}").as_bytes());
    let c = fx.write("c.cpp", body.as_bytes());
    let with_macro = labels(&extract(&b), "b.cpp");
    let control = labels(&extract(&c), "c.cpp");
    assert!(!with_macro.contains("MYLIB_EXPORT"), "{with_macro:?}");
    assert_eq!(with_macro.len(), control.len());
}

#[test]
fn cpp_export_decl_macro_keeps_offsets_and_defines() {
    let src: &[u8] = b"#define MYLIB_API __declspec(dllexport)\nMYLIB_API int f();\nDWORD WINAPI run(void*);\nEXPORT int g();\n";
    let out = normalize_cpp_export_macros(src);
    assert_eq!(out.len(), src.len());
    let lines: Vec<&[u8]> = out.split(|b| *b == b'\n').collect();
    assert_eq!(lines[0], b"#define MYLIB_API __declspec(dllexport)");
    assert_eq!(lines[1], b"          int f();");
    assert_eq!(lines[2], b"DWORD WINAPI run(void*);");
    assert_eq!(lines[3], b"EXPORT int g();");
}

// ── 0.9.123: no blanking inside comments and literals (#5581) ────────────────

#[test]
fn cpp_export_macro_in_comment_keeps_return_type_reference() {
    let fx = Fixture::new();
    let definition = "DWORD Widget::run() { return 0; }\n";
    for comment in [
        "// Implementation of the Widget class\n",
        "// Implementation of the Widget struct\n",
        "// Implementation of the Widget class\r\n",
        "// see class\n// Implementation of the Widget class\n",
    ] {
        let source = fx.write("commented.cpp", format!("{comment}{definition}").as_bytes());
        let control = fx.write("control.cpp", definition.as_bytes());
        let commented = extract(&source);
        let control_result = extract(&control);
        let edge = (
            "Widget::run()".to_string(),
            "references".to_string(),
            "DWORD".to_string(),
        );
        assert!(edges(&commented).contains(&edge), "{comment:?}");
        assert!(edges(&control_result).contains(&edge));
        assert_eq!(
            labels(&commented, "commented.cpp"),
            labels(&control_result, "control.cpp"),
            "{comment:?}"
        );
    }
}

#[test]
fn cpp_export_macro_after_directive_comment_keeps_return_type_reference() {
    let fx = Fixture::new();
    let source = fx.write(
        "directive.cpp",
        b"#include \"w.h\" // the Widget class\nDWORD Widget::run() { return 0; }\n",
    );
    let edge = (
        "Widget::run()".to_string(),
        "references".to_string(),
        "DWORD".to_string(),
    );
    assert!(edges(&extract(&source)).contains(&edge));
}

#[test]
fn cpp_export_macros_inside_comments_and_literals_are_unchanged() {
    let cases: &[&[u8]] = &[
        b"const char *s = \"see MYLIB_API docs\";",
        b"char c = 'A'; // MYLIB_EXPORT uint64_t f(int);",
        b"/* MYLIB_API int f(); */",
        b"R\"x(\nMYLIB_API int f();\n)x\"",
        b"u8R\"x(\nMYLIB_API int f();\n)x\"",
        b"const char *k = \"class FOO Bar : Base\";",
        b"// class MODULE_API Widget : public Base {",
        b"/* class MODULE_API Widget { */",
        b"R\"x(int a;\nclass MODULE_API Widget : Base {\n)x\"",
        b"'MYLIB_API int f();'",
        b"'class MODULE_API Widget :'",
        // directive tokens
        b"#define X 1 // class MODULE_API W : B\n",
        b"#include <x> /* note\nMYLIB_API int f(); */\nint g();\n",
        b"\"a\\\nMYLIB_API int f();\"",
    ];
    for source in cases {
        assert_eq!(
            normalize_cpp_export_macros(source),
            *source,
            "{}",
            String::from_utf8_lossy(source)
        );
    }
}

#[test]
fn cpp_export_macro_code_after_excluded_token_is_still_blanked() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"/* c */ MYLIB_API int f();", b"/* c */           int f();"),
        (
            b"\"s\"; class MODULE_API W {};",
            b"\"s\"; class            W {};",
        ),
        (
            b"R\"x(\nMYLIB_API int hidden();\n)x\"\nMYLIB_API int f();",
            b"R\"x(\nMYLIB_API int hidden();\n)x\"\n          int f();",
        ),
        (
            b"#endif /* a\n don't */\nMYLIB_API int f();",
            b"#endif /* a\n don't */\n          int f();",
        ),
        (
            b"#if 0\nthis isn't built\n#endif\nMYLIB_API int f();\nchar c = 'x';\n",
            b"#if 0\nthis isn't built\n#endif\n          int f();\nchar c = 'x';\n",
        ),
    ];
    for (source, expected) in cases {
        let output = normalize_cpp_export_macros(source);
        assert_eq!(
            String::from_utf8_lossy(&output),
            String::from_utf8_lossy(expected)
        );
        assert_eq!(output.len(), source.len());
    }
}

#[test]
fn cpp_export_macro_guard_and_blanking_preserve_crlf_positions() {
    let source: &[u8] = b"// MYLIB_API int hidden();\r\nMYLIB_API int f();\r\n\"class MODULE_API Hidden {\";\r\nclass MODULE_API Visible {};\r\n";
    let expected: &[u8] = b"// MYLIB_API int hidden();\r\n          int f();\r\n\"class MODULE_API Hidden {\";\r\nclass            Visible {};\r\n";
    let output = normalize_cpp_export_macros(source);
    assert_eq!(output, expected);
    let crlf = |s: &[u8]| -> Vec<usize> {
        (0..s.len())
            .filter(|&i| matches!(s[i], b'\r' | b'\n'))
            .collect()
    };
    assert_eq!(crlf(&output), crlf(source));
}
