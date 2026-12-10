//! The precise JavaScript pass (oxc, `--precise`) and sources that never
//! close what they open. The main parser cannot reduce `(((((...` without
//! its `)`, so it nests no deeper than the limit there, while oxc's parser
//! descends once per opener: such a file must be left out of the precise
//! pass, not overflow the stack of the thread that reads it. A test binary
//! of its own: an overflow aborts the whole process.
#![cfg(feature = "precise-js")]
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::PathBuf;

const DEPTH: usize = 50_000;

/// `text` as `name`, beside an ordinary file, extracted with the precise
/// pass from a thread with Rust's default 2 MiB stack (a library caller).
fn extract_precise(name: &str, text: String) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let deep = root.join(name);
    std::fs::write(&deep, text).unwrap();
    let ok = root.join("ok.js");
    std::fs::write(
        &ok,
        "function fine() { return 1; }\nfunction main() { return fine(); }\n",
    )
    .unwrap();
    let paths: Vec<PathBuf> = vec![deep, ok];
    let r = root.clone();
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            extract(
                &paths,
                &ExtractOptions {
                    root: Some(r),
                    use_cache: false,
                    parallel: false,
                    precise: true,
                    ..Default::default()
                },
            )
            .unwrap()
        })
        .unwrap()
        .join()
        .unwrap()
}

fn labels(out: &Value) -> Vec<String> {
    out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["label"].as_str())
        .map(str::to_string)
        .collect()
}

/// Unclosed brackets, 50,000 deep, in JavaScript and TypeScript.
#[test]
fn unclosed_brackets_do_not_overflow_the_precise_pass() {
    let cases = [
        ("parens.js", format!("const x = {}1\n", "(".repeat(DEPTH))),
        ("arrays.js", format!("const x = {}1\n", "[".repeat(DEPTH))),
        ("blocks.js", format!("function f() {}\n", "{".repeat(DEPTH))),
        (
            "parens.ts",
            format!("const x: number = {}1\n", "(".repeat(DEPTH)),
        ),
        (
            "blocks.ts",
            format!("function f(): void {}\n", "{".repeat(DEPTH)),
        ),
    ];
    for (name, text) in cases {
        let out = extract_precise(name, text);
        assert!(
            labels(&out).iter().any(|l| l.starts_with("fine")),
            "{name}: the ordinary file is extracted"
        );
    }
}

/// Other runs oxc descends into once per step when they are never
/// finished: prefix operators and opening tags.
#[test]
fn unfinished_prefix_runs_and_tags_do_not_overflow_the_precise_pass() {
    let cases = [
        ("nots.js", format!("const x = {}\n", "!".repeat(DEPTH))),
        ("tags.js", format!("const x = {}\n", "<a>".repeat(DEPTH))),
        ("news.ts", format!("const x = {}\n", "new ".repeat(DEPTH))),
    ];
    for (name, text) in cases {
        let out = extract_precise(name, text);
        assert!(
            labels(&out).iter().any(|l| l.starts_with("fine")),
            "{name}: the ordinary file is extracted"
        );
    }
}

/// Annex B's HTML-like comments: the main parser may read `<!--` and `-->`
/// as a comment running to the end of the line, while oxc reads them as
/// code in a module (`.mjs`, `.mts`: `<!--` in the middle of a line is `<`,
/// `!`, `--`; `-->` is `--`, `>` in strict code). Nesting on such a line,
/// closed or not, must not reach oxc unchecked.
#[test]
fn html_like_comments_do_not_hide_nesting_from_the_precise_pass() {
    let parens = format!("{}x{}", "(".repeat(DEPTH), ")".repeat(DEPTH));
    let nots = format!("{}x", "!".repeat(DEPTH));
    let lines = [
        ("x <!-- ", &parens),
        ("let y = x <!-- ", &parens),
        ("x = <!-- ", &parens),
        ("x = --> ", &parens),
        ("x\n--> ", &parens),
        ("x <!-- ", &nots),
        ("x = <!-- ", &nots),
    ];
    for ext in ["mjs", "mts", "js", "ts"] {
        for (i, (head, tail)) in lines.iter().enumerate() {
            let name = format!("comment{i}.{ext}");
            let out = extract_precise(&name, format!("export let x = 0;\n{head}{tail}\n"));
            assert!(
                labels(&out).iter().any(|l| l.starts_with("fine")),
                "{name}: the ordinary file is extracted"
            );
        }
    }
}
