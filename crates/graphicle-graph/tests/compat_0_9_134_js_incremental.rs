//! Mirrors upstream `tests/test_js_incremental_duplicate_file_labels.py` and
//! `tests/test_js_incremental_inline_export_alias.py` (Graphify 0.9.134,
//! #6312 and #6314): an incremental run keeps the JavaScript and TypeScript
//! edges of a full build.
mod compat133;
use compat133::*;
use std::collections::BTreeSet;
use std::path::Path;

type Rows = BTreeSet<Vec<String>>;

/// Every node and edge with its label, file, line and confidence.
fn rows(project: &Path) -> (Rows, Rows) {
    let graph = graph(project);
    let row = |v: &serde_json::Value, keys: &[&str]| -> Vec<String> {
        keys.iter()
            .map(|k| v[*k].as_str().unwrap_or("").to_string())
            .collect()
    };
    let nodes = nodes(&graph)
        .iter()
        .map(|n| row(n, &["id", "label", "source_file"]))
        .collect();
    let keys = [
        "source",
        "relation",
        "target",
        "source_file",
        "source_location",
        "confidence",
    ];
    (nodes, edges(&graph).iter().map(|e| row(e, &keys)).collect())
}

/// Runs `command` on `before`, writes `changed` and runs it again, and
/// compares every row with a full build. Returns the rows of both runs.
fn check(command: &str, before: &[(&str, &str)], changed: (&str, &str)) -> [(Rows, Rows); 2] {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (warm, cold) = (base.join("warm/app"), base.join("cold/app"));
    let args = |root: &Path| -> Vec<String> {
        let mut args = vec![
            command.to_string(),
            root.display().to_string(),
            "--no-cluster".into(),
        ];
        if command == "extract" {
            args.push("--code-only".into());
        }
        args
    };
    let go = |root: &Path| {
        let out = graphicle::cli::run(&args(root));
        assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
        rows(root)
    };
    for root in [&warm, &cold] {
        for (name, text) in before {
            apply(root, &[(*name, Some(*text))]);
        }
    }
    let first = go(&warm);
    apply(&warm, &[(changed.0, Some(changed.1))]);
    apply(&cold, &[(changed.0, Some(changed.1))]);
    let (found, expected) = (go(&warm), go(&cold));
    assert_eq!(found, expected, "{command} {}", changed.1);
    [first, found]
}

#[test]
fn duplicate_file_labels_match_a_fresh_build() {
    for command in COMMANDS {
        for ext in ["js", "ts"] {
            let default = [
                (
                    format!("a/Banner.{ext}"),
                    "export default function Banner() { return 1; }\n",
                ),
                (
                    format!("b/Banner.{ext}"),
                    "export default function Banner() { return 2; }\n",
                ),
                (
                    format!("a/table.{ext}"),
                    "import Banner from './Banner';\nexport function Table() { return Banner(); }\n",
                ),
            ];
            let barrel = [
                (format!("types/index.{ext}"), "export * from './dash';\n"),
                (
                    format!("types/dash.{ext}"),
                    "export function Dash() { return 1; }\n",
                ),
                (
                    format!("app/dash.{ext}"),
                    "import { Dash } from '../types';\nexport function run() { return Dash(); }\n",
                ),
            ];
            for (files, changed) in [(&default, 2), (&barrel, 0)] {
                let before: Vec<(&str, &str)> =
                    files.iter().map(|(n, t)| (n.as_str(), *t)).collect();
                let edited = format!("// edit\n{}", before[changed].1);
                let [(nodes, edges), _] = check(command, &before, (before[changed].0, &edited));
                assert!(edges.iter().any(|e| e[1] == "calls"), "{edges:?}");
                assert!(nodes.iter().any(|n| n[1].contains('/')), "{nodes:?}");
            }
        }
    }
}

const BASE: &str = r#"export const BASE_LIMIT = 5;
export function baseRun() { return 1; }
export class BaseStore {}
"#;

type Case = (
    &'static str,
    &'static str,
    &'static str,
    &'static [[&'static str; 3]],
);
/// Name, `middle.ts` after its import, `main.ts`, the edges `main.ts` owns.
const CASES: &[Case] = &[
    (
        "const",
        r#"export const LIMIT = BASE_LIMIT;
"#,
        r#"import { LIMIT } from "./middle";
export function use() { return LIMIT; }
"#,
        &[["main", "imports", "base_base_limit"]],
    ),
    (
        "typed-const",
        r#"export const LIMIT: number = BASE_LIMIT;
"#,
        r#"import { LIMIT } from "./middle";
export function use() { return LIMIT; }
"#,
        &[["main", "imports", "base_base_limit"]],
    ),
    (
        "chain",
        r#"const step = BASE_LIMIT;
export const LIMIT = step;
"#,
        r#"import { LIMIT } from "./middle";
export function use() { return LIMIT; }
"#,
        &[["main", "imports", "base_base_limit"]],
    ),
    (
        "call",
        r#"export const run = baseRun;
"#,
        r#"import { run } from "./middle";
export function use() { return run(); }
"#,
        &[
            ["main", "imports", "base_baserun"],
            ["main_use", "calls", "base_baserun"],
        ],
    ),
    (
        "extends",
        r#"export const Store = BaseStore;
"#,
        r#"import { Store } from "./middle";
export class FileStore extends Store {}
"#,
        &[
            ["main", "imports", "base_basestore"],
            ["main_filestore", "inherits", "base_basestore"],
        ],
    ),
    (
        "separate-export",
        r#"const LIMIT = BASE_LIMIT;
export { LIMIT };
"#,
        r#"import { LIMIT } from "./middle";
export function use() { return LIMIT; }
"#,
        &[["main", "imports", "base_base_limit"]],
    ),
];

/// `export const LIMIT = BASE_LIMIT` makes `LIMIT` another name for an
/// imported binding: an edited importer keeps its edges to the definition.
#[test]
fn edited_importer_resolves_through_an_unchanged_inline_export() {
    for command in COMMANDS {
        for (name, middle, main, expected) in CASES {
            let middle =
                format!("import {{ BASE_LIMIT, baseRun, BaseStore }} from \"./base\";\n{middle}");
            let edited = format!("{main}// edited\n");
            let [_, (_, edges)] = check(
                command,
                &[("base.ts", BASE), ("middle.ts", &middle), ("main.ts", main)],
                ("main.ts", &edited),
            );
            for want in *expected {
                assert!(
                    edges.iter().any(|e| e[..3] == *want),
                    "{command} {name}: {want:?} not in {edges:?}"
                );
            }
        }
    }
}
