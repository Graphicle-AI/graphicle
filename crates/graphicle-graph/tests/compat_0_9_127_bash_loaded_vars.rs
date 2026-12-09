// Adapted from Graphify 0.9.127 (74c398ce, #5574), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_extract.py
//! Bash: a `source "$VAR/x.sh"` whose script never sets VAR takes its
//! folder from a file that script sourced earlier at top level (on an
//! earlier line, or before it on the same line) and that sets VAR at its
//! own top level; the last such load in execution order decides, ahead of
//! a folder passed down by a loading script. Conditional assignments,
//! unsets and loads, loads in function bodies and unknown values fail
//! closed.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const ENV_SETS_ROOT: &str = "ROOT=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")/..\" && pwd)\"\n";
const ENV2_SETS_OTHER: &str =
    "ROOT=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")/..\" && pwd)/other\"\n";

type Pairs = BTreeSet<(String, String)>;

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn edges(result: &Value, relation: &str) -> Pairs {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn run(root: &Path, files: Vec<PathBuf>) -> Value {
    let options = ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.join("c")),
        parallel: false,
        ..Default::default()
    };
    extract(&files, &options).unwrap()
}

/// `_bash_5574_theme`: bin/tool sets HERE to the repository folder; lib/
/// and other/ each hold a greet.sh.
fn theme(tool_body: &str, env_body: &str, env2_body: Option<&str>) -> (Pairs, Pairs) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![write(
        &root.join("bin/tool"),
        &format!(
            "#!/usr/bin/env bash\nHERE=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\n{tool_body}"
        ),
    )];
    files.push(write(&root.join("lib/env.sh"), env_body));
    if let Some(body) = env2_body {
        files.push(write(&root.join("lib/env2.sh"), body));
    }
    for d in ["lib", "other"] {
        files.push(write(
            &root.join(d).join("greet.sh"),
            "greet() { echo hello; }\n",
        ));
    }
    let result = run(&root, files);
    (edges(&result, "imports_from"), edges(&result, "calls"))
}

fn has(set: &Pairs, a: &str, b: &str) -> bool {
    set.contains(&(a.to_string(), b.to_string()))
}

fn no_greet(imports: &Pairs) -> bool {
    !imports
        .iter()
        .any(|(_, t)| t == "lib_greet" || t == "other_greet")
}

#[test]
fn var_set_by_a_file_the_script_loads_resolves() {
    let (imports, calls) = theme(
        ". \"$HERE/lib/env.sh\"\n. \"$ROOT/lib/greet.sh\"\ngreet\n",
        ENV_SETS_ROOT,
        None,
    );
    assert!(has(&imports, "bin_tool", "lib_env"), "{imports:?}");
    assert!(has(&imports, "bin_tool", "lib_greet"), "{imports:?}");
    assert!(
        has(&calls, "bin_tool__entry", "lib_greet_greet"),
        "{calls:?}"
    );
    assert!(
        !imports.iter().any(|(_, t)| t == "other_greet"),
        "{imports:?}"
    );
}

#[test]
fn var_from_a_loaded_file_only_counts_after_the_load() {
    let (imports, _) = theme(
        ". \"$ROOT/lib/greet.sh\"\n. \"$HERE/lib/env.sh\"\n",
        ENV_SETS_ROOT,
        None,
    );
    assert!(has(&imports, "bin_tool", "lib_env"), "{imports:?}");
    assert!(no_greet(&imports), "{imports:?}");
}

#[test]
fn var_set_conditionally_by_a_loaded_file_stays_unresolved() {
    for env_body in [
        format!("if true; then\n  {ENV_SETS_ROOT}fi\n"),
        format!("setup() {{\n  {ENV_SETS_ROOT}}}\n"),
        format!("{ENV_SETS_ROOT}if [ -n \"$X\" ]; then ROOT=\"$X\"; fi\n"),
    ] {
        let (imports, _) = theme(
            ". \"$HERE/lib/env.sh\"\n. \"$ROOT/lib/greet.sh\"\n",
            &env_body,
            None,
        );
        assert!(no_greet(&imports), "{env_body:?}: {imports:?}");
    }
}

#[test]
fn the_last_loaded_file_to_set_a_var_wins() {
    let (imports, _) = theme(
        ". \"$HERE/lib/env.sh\"\n. \"$HERE/lib/env2.sh\"\n. \"$ROOT/greet.sh\"\n",
        ENV_SETS_ROOT,
        Some(ENV2_SETS_OTHER),
    );
    assert!(has(&imports, "bin_tool", "other_greet"), "{imports:?}");
    assert!(!has(&imports, "bin_tool", "lib_greet"), "{imports:?}");
}

#[test]
fn a_load_earlier_on_the_same_line_sets_the_var() {
    let (imports, _) = theme(
        ". \"$HERE/lib/env.sh\"; . \"$ROOT/lib/greet.sh\"\n",
        ENV_SETS_ROOT,
        None,
    );
    assert!(has(&imports, "bin_tool", "lib_greet"), "{imports:?}");
    assert!(!has(&imports, "bin_tool", "other_greet"), "{imports:?}");
}

#[test]
fn a_load_later_on_the_same_line_does_not_set_the_var() {
    let (imports, _) = theme(
        ". \"$ROOT/lib/greet.sh\"; . \"$HERE/lib/env.sh\"\n",
        ENV_SETS_ROOT,
        None,
    );
    assert!(has(&imports, "bin_tool", "lib_env"), "{imports:?}");
    assert!(no_greet(&imports), "{imports:?}");
}

#[test]
fn the_later_of_two_loads_on_one_line_wins() {
    let (imports, _) = theme(
        ". \"$HERE/lib/env.sh\"; . \"$HERE/lib/env2.sh\"\n. \"$ROOT/greet.sh\"\n",
        ENV_SETS_ROOT,
        Some(ENV2_SETS_OTHER),
    );
    assert!(has(&imports, "bin_tool", "other_greet"), "{imports:?}");
    assert!(!has(&imports, "bin_tool", "lib_greet"), "{imports:?}");
}

#[test]
fn a_later_load_with_an_unknown_value_blocks_the_var() {
    let (imports, _) = theme(
        ". \"$HERE/lib/env.sh\"\n. \"$HERE/lib/env2.sh\"\n. \"$ROOT/lib/greet.sh\"\n",
        ENV_SETS_ROOT,
        Some("ROOT=\"$RUNTIME_ROOT\"\n"),
    );
    assert!(no_greet(&imports), "{imports:?}");
}

/// bin/tool passes ROOT=other to lib/mid.sh, which then loads env.sh that
/// resets ROOT to lib/: mid's next "$ROOT/greet.sh" is lib/greet.sh
/// (#5574), not the loader's other/greet.sh (#5563).
#[test]
fn loaded_file_var_overrides_the_loaders_value() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![
        write(
            &root.join("bin/tool"),
            "#!/usr/bin/env bash\nROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)/other\"\n\
             . \"$ROOT/../lib/mid.sh\"\n",
        ),
        write(
            &root.join("lib/mid.sh"),
            ". \"$ROOT/../lib/env.sh\"\n. \"$ROOT/greet.sh\"\n",
        ),
        write(
            &root.join("lib/env.sh"),
            "ROOT=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")\" && pwd)\"\n",
        ),
    ];
    for d in ["lib", "other"] {
        files.push(write(&root.join(d).join("greet.sh"), "greet() { :; }\n"));
    }
    let imports = edges(&run(&root, files), "imports_from");
    assert!(has(&imports, "bin_tool", "lib_mid"), "{imports:?}");
    assert!(has(&imports, "lib_mid", "lib_env"), "{imports:?}");
    assert!(has(&imports, "lib_mid", "lib_greet"), "{imports:?}");
    assert!(!has(&imports, "lib_mid", "other_greet"), "{imports:?}");
}

#[test]
fn a_conditional_load_does_not_set_vars() {
    for tool_body in [
        "if [ -f \"$HERE/lib/env.sh\" ]; then . \"$HERE/lib/env.sh\"; fi\n. \"$ROOT/lib/greet.sh\"\n",
        "[ -f \"$HERE/lib/env.sh\" ] && . \"$HERE/lib/env.sh\"\n. \"$ROOT/lib/greet.sh\"\n",
        "while false; do . \"$HERE/lib/env.sh\"; done\n. \"$ROOT/lib/greet.sh\"\n",
    ] {
        let (imports, _) = theme(tool_body, ENV_SETS_ROOT, None);
        assert!(no_greet(&imports), "{tool_body:?}: {imports:?}");
    }
}

#[test]
fn a_conditional_unset_in_a_loaded_file_blocks_the_var() {
    for unset_line in [
        "if [ -n \"$X\" ]; then unset ROOT; fi\n",
        "[ -n \"$X\" ] && unset ROOT\n",
        "reset() { unset ROOT; }\n",
    ] {
        let (imports, _) = theme(
            ". \"$HERE/lib/env.sh\"\n. \"$ROOT/lib/greet.sh\"\n",
            &format!("{ENV_SETS_ROOT}{unset_line}"),
            None,
        );
        assert!(no_greet(&imports), "{unset_line:?}: {imports:?}");
    }
}

#[test]
fn a_load_inside_a_function_does_not_set_vars_by_line() {
    let (imports, _) = theme(
        "load_env() { . \"$HERE/lib/env.sh\"; }\n. \"$ROOT/lib/greet.sh\"\nload_env\n",
        ENV_SETS_ROOT,
        None,
    );
    assert!(no_greet(&imports), "{imports:?}");
}
