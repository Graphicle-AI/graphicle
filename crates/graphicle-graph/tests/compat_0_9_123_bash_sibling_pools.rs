// Adapted from Graphify 0.9.123 (4b198d13, #5564), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_symbol_resolution.py
//! Bash: a sourced library's call reaches a sibling library loaded by the
//! same entry script (INFERRED), after its own direct and transitive
//! loads (EXTRACTED); ambiguity inside one pool leaves it unresolved; the
//! incremental resolution context carries the pools.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn options(root: &Path, cache: PathBuf) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(cache),
        parallel: false,
        ..Default::default()
    }
}

fn calls(result: &Value) -> BTreeSet<(String, String, String)> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn has(calls: &BTreeSet<(String, String, String)>, source: &str, target: &str, c: &str) -> bool {
    calls.contains(&(source.into(), target.into(), c.into()))
}

#[test]
fn sibling_libraries_sourced_by_same_entry_resolve_cross_calls() {
    let (_dir, root) = tmp();
    let tool = write(
        &root.join("bin/tool"),
        "#!/usr/bin/env bash\nROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\n. \"$ROOT/lib/a.sh\"\n. \"$ROOT/lib/b.sh\"\ngreet\n",
    );
    let a = write(&root.join("lib/a.sh"), "greet() { shout hello; }\n");
    let b = write(&root.join("lib/b.sh"), "shout() { echo \"$1\"; }\n");
    let result = extract(&[tool, a, b], &options(&root, root.clone())).unwrap();
    let calls = calls(&result);
    assert!(
        has(&calls, "bin_tool__entry", "lib_a_greet", "EXTRACTED"),
        "{calls:?}"
    );
    assert!(
        has(&calls, "lib_a_greet", "lib_b_shout", "INFERRED"),
        "{calls:?}"
    );
}

#[test]
fn sibling_pool_precedence_multipool_ambiguity_and_isolation() {
    let (_dir, root) = tmp();
    let lib = root.join("lib");
    let tool1 = write(
        &root.join("tool1.sh"),
        "#!/usr/bin/env bash\nsource ./lib/shared.sh\nsource ./lib/b1.sh\n",
    );
    let tool2 = write(
        &root.join("tool2.sh"),
        "#!/usr/bin/env bash\nsource ./lib/shared.sh\nsource ./lib/b2.sh\n",
    );
    let shared = write(
        &lib.join("shared.sh"),
        "#!/usr/bin/env bash\nsource ./own.sh\nrun_all() { shout; local_first; never_cross; }\n",
    );
    let b1 = write(
        &lib.join("b1.sh"),
        "#!/usr/bin/env bash\nshout() { :; }\nlocal_first() { :; }\n",
    );
    let b2 = write(&lib.join("b2.sh"), "#!/usr/bin/env bash\nshout() { :; }\n");
    let own = write(
        &lib.join("own.sh"),
        "#!/usr/bin/env bash\nlocal_first() { :; }\n",
    );
    let unrelated = write(
        &lib.join("unrelated.sh"),
        "#!/usr/bin/env bash\nnever_cross() { :; }\n",
    );
    let isolated = write(
        &root.join("isolated_tool.sh"),
        "#!/usr/bin/env bash\nsource ./lib/unrelated.sh\n",
    );
    let result = extract(
        &[
            tool1,
            tool2,
            isolated,
            shared.clone(),
            b1.clone(),
            b2.clone(),
            own.clone(),
            unrelated,
        ],
        &options(&root, root.clone()),
    )
    .unwrap();
    let calls = calls(&result);
    assert!(
        has(&calls, "lib_shared_run_all", "lib_b1_shout", "INFERRED"),
        "{calls:?}"
    );
    assert!(
        has(&calls, "lib_shared_run_all", "lib_b2_shout", "INFERRED"),
        "{calls:?}"
    );
    assert!(
        has(
            &calls,
            "lib_shared_run_all",
            "lib_own_local_first",
            "EXTRACTED"
        ),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.1 == "lib_b1_local_first"),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.1 == "lib_unrelated_never_cross"),
        "{calls:?}"
    );

    // Ambiguity inside one pool (the tool loads both b1 and b2).
    let ambig = write(
        &root.join("ambig_tool.sh"),
        "#!/usr/bin/env bash\nsource ./lib/shared.sh\nsource ./lib/b1.sh\nsource ./lib/b2.sh\n",
    );
    let result = extract(
        &[ambig, shared, b1, b2, own],
        &options(&root, root.join("ambig_cache")),
    )
    .unwrap();
    let ambiguous = calls(&result)
        .into_iter()
        .filter(|c| c.0 == "lib_shared_run_all" && c.1.contains("shout"))
        .collect::<Vec<_>>();
    assert_eq!(ambiguous, vec![]);
}

#[test]
fn sibling_pool_transitive_cycles_and_incremental_context() {
    let (_dir, root) = tmp();
    let entry = write(
        &root.join("entry.sh"),
        "#!/usr/bin/env bash\nsource ./lib/mid.sh\nsource ./lib/b.sh\n",
    );
    let mid = write(
        &root.join("lib/mid.sh"),
        "#!/usr/bin/env bash\nsource ./a.sh\n",
    );
    let a = write(
        &root.join("lib/a.sh"),
        "#!/usr/bin/env bash\nsource ./mid.sh\ngreet() { shout; }\n",
    );
    let b = write(
        &root.join("lib/b.sh"),
        "#!/usr/bin/env bash\nshout() { :; }\n",
    );
    let full = extract(&[entry, mid, a.clone(), b], &options(&root, root.clone())).unwrap();
    let pairs = |result: &Value| {
        calls(result)
            .into_iter()
            .map(|c| (c.0, c.1))
            .collect::<BTreeSet<_>>()
    };
    assert!(
        pairs(&full).contains(&("lib_a_greet".into(), "lib_b_shout".into())),
        "{:?}",
        pairs(&full)
    );

    write(
        &a,
        "#!/usr/bin/env bash\nsource ./mid.sh\ngreet() { shout; }\nagain() { shout; }\n",
    );
    // Upstream compares with the relative "lib/a.sh"; either spelling.
    let from_a = |v: &Value| {
        let file = v["source_file"].as_str().unwrap_or("");
        file == "lib/a.sh" || Path::new(file) == a
    };
    let context_nodes = full["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| !from_a(n))
        .cloned()
        .collect();
    let context_edges = full["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !from_a(e))
        .cloned()
        .collect();
    let incremental = extract(
        &[a],
        &ExtractOptions {
            resolution_context_nodes: context_nodes,
            resolution_context_edges: context_edges,
            ..options(&root, root.clone())
        },
    )
    .unwrap();
    let got = pairs(&incremental);
    assert!(
        got.contains(&("lib_a_greet".into(), "lib_b_shout".into())),
        "{got:?}"
    );
    assert!(
        got.contains(&("lib_a_again".into(), "lib_b_shout".into())),
        "{got:?}"
    );
}
