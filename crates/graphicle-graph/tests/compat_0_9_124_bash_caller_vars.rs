// Adapted from Graphify 0.9.124 (69fe8e0e, #5563), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_extract.py, tests/test_symbol_resolution.py,
// tests/test_unc_probe_guard.py
//! Bash: a sourced script's `source "$VAR/..."` line binds through the
//! folder its callers give VAR, in source order; conflicting, blocked and
//! unknown folders fail closed; a caller's folder replaces the script-dir
//! guess; folders outside the scan root or spelled as UNC paths are never
//! looked at.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::bash::extract_bash;
use graphicle::extractors::markdown::enter_scan_root;
use graphicle::symbol_resolution::resolve_bash_source_edges;
use serde_json::{Value, json};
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

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn s(value: &Value) -> String {
    value.as_str().unwrap_or("").to_string()
}

fn relation(result: &Value, relation: &str) -> Vec<Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .cloned()
        .collect()
}

fn imports_of(result: &Value) -> BTreeSet<(String, String)> {
    relation(result, "imports_from")
        .iter()
        .map(|e| (s(&e["source"]), s(&e["target"])))
        .collect()
}

fn calls_of(result: &Value) -> BTreeSet<(String, String, String)> {
    relation(result, "calls")
        .iter()
        .map(|e| (s(&e["source"]), s(&e["target"]), s(&e["confidence"])))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

fn triple(a: &str, b: &str, c: &str) -> (String, String, String) {
    (a.into(), b.into(), c.into())
}

// ---------------------------------------------------------------- extract

#[test]
fn caller_defined_var_resolves_sourced_chain_and_calls() {
    let (_dir, root) = tmp();
    let tool = write(
        &root.join("bin/tool"),
        "#!/usr/bin/env bash\n\
         SCRIPT_DIR=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
         ROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\n\
         LIB=\"$ROOT/lib\"\n\
         . \"$LIB/alpha.sh\"\n\
         . \"$ROOT/lib/gamma.sh\"\n\
         alpha\n",
    );
    let alpha = write(
        &root.join("lib/alpha.sh"),
        ". \"$ROOT/lib/beta.sh\"\n. \"$(dirname \"$SCRIPT_DIR\")/lib/delta.sh\"\nalpha() { beta; delta_fn; }\n",
    );
    let beta = write(&root.join("lib/beta.sh"), "beta() { echo beta; }\n");
    let gamma = write(&root.join("lib/gamma.sh"), "gamma() { beta; }\n");
    let delta = write(&root.join("lib/delta.sh"), "delta_fn() { echo delta; }\n");
    let result = extract(
        &[tool, alpha, beta, gamma, delta],
        &options(&root, root.clone()),
    )
    .unwrap();
    let imports = imports_of(&result);
    let calls = calls_of(&result);
    assert!(
        imports.contains(&pair("bin_tool", "lib_alpha")),
        "{imports:?}"
    );
    assert!(
        imports.contains(&pair("lib_alpha", "lib_beta")),
        "{imports:?}"
    );
    assert!(
        imports.contains(&pair("lib_alpha", "lib_delta")),
        "{imports:?}"
    );
    assert!(
        calls.contains(&triple("bin_tool__entry", "lib_alpha_alpha", "EXTRACTED")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&triple("lib_alpha_alpha", "lib_beta_beta", "EXTRACTED")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&triple(
            "lib_alpha_alpha",
            "lib_delta_delta_fn",
            "EXTRACTED"
        )),
        "{calls:?}"
    );
    assert!(
        calls.contains(&triple("lib_gamma_gamma", "lib_beta_beta", "INFERRED")),
        "{calls:?}"
    );
}

#[test]
fn source_order_snapshot_and_dynamic_overwrite() {
    let (_dir, root) = tmp();
    let item_a = write(&root.join("dir_a/item.sh"), "item_a() { :; }\n");
    let item_b = write(&root.join("dir_b/item.sh"), "item_b() { :; }\n");
    let dir_a = root.join("dir_a").display().to_string();
    let dir_b = root.join("dir_b").display().to_string();
    let loaded = |name: &str| write(&root.join(name), ". \"$BASE/item.sh\"\n");
    let early = loaded("early.sh");
    let mid = loaded("mid.sh");
    let late = loaded("late.sh");
    let after_dyn = loaded("after_dyn.sh");
    let after_unset = loaded("after_unset.sh");
    let outer = write(
        &root.join("outer.sh"),
        &format!("#!/usr/bin/env bash\nBASE=\"{dir_a}\"\n. ./inner.sh\n"),
    );
    let fn_loader = write(
        &root.join("fn_loader.sh"),
        &format!(
            "#!/usr/bin/env bash\nload_late() {{ . ./late.sh; }}\nexport BASE=\"{dir_b}\"\nload_late\n"
        ),
    );
    let inner = write(
        &root.join("inner.sh"),
        &format!(
            "#!/usr/bin/env bash\nBASE=\"{dir_a}\"\n. ./mid.sh\nBASE=\"$RUNTIME_ENV\"\n. ./after_dyn.sh\nBASE=\"{dir_a}\"\nunset BASE\n. ./after_unset.sh\n"
        ),
    );
    let isolated = write(
        &root.join("isolated.sh"),
        &format!("#!/usr/bin/env bash\n. ./early.sh\nBASE=\"{dir_a}\"\n"),
    );

    // early.sh is sourced before BASE is set: it must not see BASE.
    let iso = extract(
        &[isolated, early, item_a.clone()],
        &options(&root, root.join("c1")),
    )
    .unwrap();
    let iso_imports = imports_of(&iso);
    assert!(
        !iso_imports.contains(&pair("early", "dir_a_item")),
        "{iso_imports:?}"
    );

    // Snapshot order, function-body deferral, dynamic overwrite and unset.
    let res = extract(
        &[
            outer,
            inner,
            fn_loader,
            mid,
            late,
            after_dyn,
            after_unset,
            item_a.clone(),
            item_b.clone(),
        ],
        &options(&root, root.join("c2")),
    )
    .unwrap();
    let imports = imports_of(&res);
    assert!(imports.contains(&pair("mid", "dir_a_item")), "{imports:?}");
    assert!(imports.contains(&pair("late", "dir_b_item")), "{imports:?}");
    assert!(
        !imports.iter().any(|(s, _)| s == "after_dyn"),
        "{imports:?}"
    );
    assert!(
        !imports.iter().any(|(s, _)| s == "after_unset"),
        "{imports:?}"
    );

    // A reassignment within one file is read per `source` line.
    let seq = write(
        &root.join("seq.sh"),
        "#!/usr/bin/env bash\n\
         ROOT=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
         DIR=\"$ROOT/dir_a\"\n\
         . \"$DIR/item.sh\"\n\
         DIR=\"$ROOT/dir_b\"\n\
         . \"$DIR/item.sh\"\n",
    );
    let seq_res = extract(&[seq, item_a, item_b], &options(&root, root.join("c3"))).unwrap();
    let seq_imports = relation(&seq_res, "imports_from")
        .iter()
        .map(|e| (s(&e["source"]), s(&e["target"]), s(&e["source_location"])))
        .collect::<BTreeSet<_>>();
    assert!(
        seq_imports.contains(&triple("seq", "dir_a_item", "L4")),
        "{seq_imports:?}"
    );
    assert!(
        seq_imports.contains(&triple("seq", "dir_b_item", "L6")),
        "{seq_imports:?}"
    );
}

#[test]
fn nested_chain_additive_shadowing_and_decoy_supersede() {
    let (_dir, root) = tmp();
    let shadow_dir = root.join("shadow");
    let entry = write(
        &root.join("entry.sh"),
        "#!/usr/bin/env bash\n\
         ROOT=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
         OVERRIDE=\"$ROOT/mod\"\n\
         . \"$ROOT/lib/boot.sh\"\n",
    );
    let boot = write(
        &root.join("lib/boot.sh"),
        &format!(
            "OVERRIDE=\"{}\"\n. \"$ROOT/lib/mid.sh\"\n",
            shadow_dir.display()
        ),
    );
    let mid = write(
        &root.join("lib/mid.sh"),
        ". \"$ROOT/lib/beta.sh\"\n. \"$OVERRIDE/x.sh\"\ncall_both() { real_fn; shadow_fn; }\n",
    );
    let real_beta = write(&root.join("lib/beta.sh"), "real_fn() { :; }\n");
    let decoy_beta = write(&root.join("lib/lib/beta.sh"), "real_fn() { :; }\n");
    let mod_x = write(&root.join("mod/x.sh"), "shadow_fn() { :; }\n");
    let shadow_x = write(&shadow_dir.join("x.sh"), "shadow_fn() { :; }\n");

    let res = extract(
        &[
            entry,
            boot,
            mid.clone(),
            real_beta.clone(),
            decoy_beta.clone(),
            mod_x,
            shadow_x,
        ],
        &options(&root, root.join("c_real")),
    )
    .unwrap();
    let imports = imports_of(&res);
    let calls = calls_of(&res)
        .into_iter()
        .map(|(s, t, _)| (s, t))
        .collect::<BTreeSet<_>>();
    assert!(
        imports.contains(&pair("lib_mid", "lib_beta")),
        "{imports:?}"
    );
    assert!(
        !imports.contains(&pair("lib_mid", "lib_lib_beta")),
        "decoy survived: {imports:?}"
    );
    assert!(
        imports.contains(&pair("lib_mid", "shadow_x")),
        "{imports:?}"
    );
    assert!(
        !imports.contains(&pair("lib_mid", "mod_x")),
        "shadowing failed: {imports:?}"
    );
    assert!(
        calls.contains(&pair("lib_mid_call_both", "lib_beta_real_fn")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&pair("lib_mid_call_both", "shadow_x_shadow_fn")),
        "{calls:?}"
    );

    // Without entry and boot, mid keeps the script-dir guess lib/lib/beta.sh.
    let standalone = extract(
        &[mid, real_beta, decoy_beta],
        &options(&root, root.join("c_fb")),
    )
    .unwrap();
    let st_imports = imports_of(&standalone);
    assert!(
        st_imports.contains(&pair("lib_mid", "lib_lib_beta")),
        "{st_imports:?}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn caller_var_fail_closed_and_cache_portability() {
    let (_dir, base) = tmp();
    write(&base.join("outside.sh"), "secret() { :; }\n");
    let build_tree = |at: &Path| {
        let proj = at.join("proj");
        let tool = write(
            &proj.join("bin/tool"),
            "#!/usr/bin/env bash\n\
             ROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\n\
             . \"$ROOT/lib/alpha.sh\"\n\
             alpha\n",
        );
        let alpha = write(
            &proj.join("lib/alpha.sh"),
            ". \"$ROOT/lib/beta.sh\"\n. \"$UNKNOWN/lib/beta.sh\"\n. \"$ROOT/../../outside.sh\"\nalpha() { beta; }\n",
        );
        let beta = write(&proj.join("lib/beta.sh"), "beta() { :; }\n");
        (proj, vec![tool, alpha, beta])
    };
    let (proj_a, files_a) = build_tree(&base.join("root_a"));
    let res_a = extract(&files_a, &options(&proj_a, proj_a.clone())).unwrap();
    let imports_a = imports_of(&res_a);
    assert!(
        imports_a.contains(&pair("lib_alpha", "lib_beta")),
        "{imports_a:?}"
    );
    assert!(
        !res_a["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| s(&e["target"]).contains("outside")),
        "{res_a}"
    );

    let proj_b = base.join("root_b/proj");
    copy_tree(&proj_a, &proj_b);
    let files_b = vec![
        proj_b.join("bin/tool"),
        proj_b.join("lib/alpha.sh"),
        proj_b.join("lib/beta.sh"),
    ];
    let warm = extract(&files_b, &options(&proj_b, proj_b.clone())).unwrap();
    let cold = extract(&files_b, &options(&proj_b, base.join("cold_b_cache"))).unwrap();
    let ids = |result: &Value| {
        let nodes = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| s(&n["id"]))
            .collect::<BTreeSet<_>>();
        let edges = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (s(&e["source"]), s(&e["target"]), s(&e["relation"])))
            .collect::<BTreeSet<_>>();
        (nodes, edges)
    };
    let (warm_nodes, warm_edges) = ids(&warm);
    let (cold_nodes, cold_edges) = ids(&cold);
    assert_eq!(warm_nodes, cold_nodes);
    assert_eq!(warm_edges, cold_edges);
    assert!(
        !warm_nodes.iter().any(|id| id.contains("root_a")),
        "{warm_nodes:?}"
    );
    assert!(
        warm_edges.contains(&triple("lib_alpha_alpha", "lib_beta_beta", "calls")),
        "{warm_edges:?}"
    );
}

// ------------------------------------------------------ symbol resolution

fn file(sources: Value, var_sources: Value) -> Value {
    json!({"nodes": [], "raw_calls": [], "bash_sources": sources, "bash_var_sources": var_sources})
}

fn has_edge(edges: &[Value], source: &str, target: Option<&str>) -> bool {
    edges
        .iter()
        .any(|e| e["source"] == source && target.is_none_or(|t| e["target"] == t))
}

#[test]
fn caller_var_multicaller_conflict_poison_agreement_and_cycle() {
    let (_dir, root) = tmp();
    let a_target = write(&root.join("a/target.sh"), "t_fn() { :; }\n");
    let b_target = write(&root.join("b/target.sh"), "t_fn() { :; }\n");
    let shared = write(&root.join("shared.sh"), ". \"$ROOT/target.sh\"\n");
    let c1 = write(&root.join("c1.sh"), "#!/usr/bin/env bash\n");
    let c2 = write(&root.join("c2.sh"), "#!/usr/bin/env bash\n");
    let top2 = write(&root.join("top2.sh"), "#!/usr/bin/env bash\n");
    let a = root.join("a").display().to_string();
    let b = root.join("b").display().to_string();
    let root_var = json!([{"var_name": "ROOT", "suffix": "target.sh", "dirname": false}]);

    // 1. One caller gives /a, another never names ROOT: resolves to /a.
    let agree = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./shared.sh", "var_bases": {"ROOT": a}}]),
                json!([]),
            ),
            file(json!([{"target_path": "./shared.sh"}]), json!([])),
            file(json!([]), root_var.clone()),
            file(json!([]), json!([])),
        ],
        &[c1.clone(), c2.clone(), shared.clone(), a_target.clone()],
        &root,
        &[],
    )
    .unwrap();
    assert!(has_edge(&agree, "shared", Some("a_target")), "{agree:?}");

    // 2. Two spellings of one folder (a/.) are one identity.
    let canon = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./shared.sh", "var_bases": {"ROOT": a}}]),
                json!([]),
            ),
            file(
                json!([{"target_path": "./shared.sh", "var_bases": {"ROOT": format!("{a}/.")}}]),
                json!([]),
            ),
            file(json!([]), root_var.clone()),
            file(json!([]), json!([])),
        ],
        &[c1.clone(), c2.clone(), shared.clone(), a_target.clone()],
        &root,
        &[],
    )
    .unwrap();
    assert!(has_edge(&canon, "shared", Some("a_target")), "{canon:?}");

    // 3. Transitive conflict (c1 -> /a; top2 -> /b -> c2 -> shared).
    let conflict = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./shared.sh", "var_bases": {"ROOT": a}}]),
                json!([]),
            ),
            file(
                json!([{"target_path": "./c2.sh", "var_bases": {"ROOT": b}}]),
                json!([]),
            ),
            file(json!([{"target_path": "./shared.sh"}]), json!([])),
            file(json!([]), root_var.clone()),
            file(json!([]), json!([])),
            file(json!([]), json!([])),
        ],
        &[
            c1.clone(),
            top2.clone(),
            c2.clone(),
            shared.clone(),
            a_target.clone(),
            b_target,
        ],
        &root,
        &[],
    )
    .unwrap();
    assert!(!has_edge(&conflict, "shared", None), "{conflict:?}");

    // 4. Transitive poison (c1 -> /a; top2 blocks ROOT -> c2 -> shared).
    let poison = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./shared.sh", "var_bases": {"ROOT": a}}]),
                json!([]),
            ),
            file(
                json!([{"target_path": "./c2.sh", "blocked_vars": ["ROOT"]}]),
                json!([]),
            ),
            file(json!([{"target_path": "./shared.sh"}]), json!([])),
            file(json!([]), root_var),
            file(json!([]), json!([])),
        ],
        &[c1.clone(), top2, c2, shared, a_target.clone()],
        &root,
        &[],
    )
    .unwrap();
    assert!(!has_edge(&poison, "shared", None), "{poison:?}");

    // 5. A cycle ends, and `$(dirname "$VAR")` binds through the caller.
    let cyc_a = write(&root.join("cyc_a.sh"), "#!/bin/bash\n");
    let cyc_b = write(&root.join("cyc_b.sh"), "#!/bin/bash\n");
    fs::create_dir_all(root.join("a/sub")).unwrap();
    let sub = root.join("a/sub").display().to_string();
    let cycle = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./cyc_a.sh", "var_bases": {"ROOT": sub}}]),
                json!([]),
            ),
            file(json!([{"target_path": "./cyc_b.sh"}]), json!([])),
            file(
                json!([{"target_path": "./cyc_a.sh"}]),
                json!([
                    {"var_name": "ROOT", "suffix": "target.sh", "dirname": true},
                    "bad-entry",
                    {"var_name": null, "suffix": "../evil.sh"}
                ]),
            ),
            file(json!([]), json!([])),
        ],
        &[c1, cyc_a, cyc_b, a_target],
        &root,
        &[],
    )
    .unwrap();
    assert!(has_edge(&cycle, "cyc_b", Some("a_target")), "{cycle:?}");
}

// ------------------------------------------------------ UNC probe guard

/// A tracked variable spelled as a UNC path is not followed (on Unix `//x`
/// is the local `/x`, so a real file reached that way shows the check
/// comes before any look).
#[cfg(unix)]
#[test]
fn tracked_var_unc_is_not_followed() {
    let (_dir, root) = tmp();
    let lib = write(&root.join("share/x.sh"), "helper() { :; }\n");
    let script = write(
        &root.join("run.sh"),
        &format!(
            "#!/bin/bash\nUNC=\"/{}\"\nsource \"$UNC/x.sh\"\n",
            root.join("share").display()
        ),
    );
    let result = extract_bash(&script).unwrap();
    let linked = result["edges"].as_array().unwrap().iter().any(|e| {
        e["target_file"]
            .as_str()
            .is_some_and(|t| t.ends_with("x.sh"))
    });
    assert!(!linked, "{result}");
    assert!(lib.is_file());
    assert_eq!(result["bash_sources"], json!([]), "{result}");
    assert_eq!(result["bash_var_sources"], json!([]), "{result}");
}

/// A tracked folder outside the scan root is never looked at, and a file
/// of that name beside the script is not taken in its place.
#[test]
fn out_of_tree_tracked_var_is_never_probed() {
    let (_dir, base) = tmp();
    let project = base.join("project");
    write(&base.join("outside/passwd"), "# outside\n");
    write(&project.join("passwd"), "# local decoy\n");
    let script = write(
        &project.join("build.sh"),
        &format!(
            "#!/bin/bash\nOUT=\"{}\"\n. \"$OUT/passwd\"\n",
            base.join("outside").display()
        ),
    );
    let _root = enter_scan_root(Some(&project));
    let result = extract_bash(&script).unwrap();
    assert!(relation(&result, "imports_from").is_empty(), "{result}");
    assert_eq!(result["bash_sources"], json!([]), "{result}");
    assert_eq!(result["bash_var_sources"], json!([]), "{result}");
}

/// A caller's folder spelled as a UNC path fails closed in the cross-file
/// pass, before any look.
#[cfg(unix)]
#[test]
fn cross_file_unc_var_base_is_never_probed() {
    let (_dir, root) = tmp();
    let a_sh = write(&root.join("a.sh"), "#!/bin/bash\nsource ./b.sh\n");
    let b_sh = write(&root.join("b.sh"), "#!/bin/bash\nsource \"$UNC/x.sh\"\n");
    let x_sh = write(&root.join("share/x.sh"), "helper() { :; }\n");
    let unc = format!("/{}", root.join("share").display());
    let edges = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./b.sh", "var_bases": {"UNC": unc}}]),
                json!([]),
            ),
            file(
                json!([]),
                json!([{"var_name": "UNC", "suffix": "x.sh", "dirname": false}]),
            ),
            file(json!([]), json!([])),
        ],
        &[a_sh, b_sh, x_sh],
        &root,
        &[],
    )
    .unwrap();
    assert!(!has_edge(&edges, "b", None), "{edges:?}");
    // The same folder spelled plainly binds, so the refusal is the guard's.
    let plain = root.join("share").display().to_string();
    let edges = resolve_bash_source_edges(
        &[
            file(
                json!([{"target_path": "./b.sh", "var_bases": {"UNC": plain}}]),
                json!([]),
            ),
            file(
                json!([]),
                json!([{"var_name": "UNC", "suffix": "x.sh", "dirname": false}]),
            ),
            file(json!([]), json!([])),
        ],
        &[
            root.join("a.sh"),
            root.join("b.sh"),
            root.join("share/x.sh"),
        ],
        &root,
        &[],
    )
    .unwrap();
    assert!(has_edge(&edges, "b", Some("share_x")), "{edges:?}");
}

// ------------------------------------------------- Graphicle guards and caps

/// A tracked folder reached through a link that leads out of the scan root
/// is not followed; a link that stays inside still binds, spelled as
/// written.
#[cfg(unix)]
#[test]
fn tracked_var_through_link_out_of_root_is_not_followed() {
    let (_dir, base) = tmp();
    let project = base.join("project");
    write(&base.join("outside/x.sh"), "secret() { :; }\n");
    write(&project.join("real/y.sh"), "inner() { :; }\n");
    std::os::unix::fs::symlink(base.join("outside"), project.join("lib")).unwrap();
    std::os::unix::fs::symlink(project.join("real"), project.join("inner")).unwrap();
    let script = write(
        &project.join("run.sh"),
        "#!/bin/bash\nD=./lib\nsource \"$D/x.sh\"\nE=./inner\nsource \"$E/y.sh\"\n",
    );
    let _root = enter_scan_root(Some(&project));
    let result = extract_bash(&script).unwrap();
    let targets = relation(&result, "imports_from")
        .iter()
        .map(|e| s(&e["target_file"]))
        .collect::<Vec<_>>();
    assert!(
        !targets.iter().any(|t| t.ends_with("x.sh")),
        "{result}"
    );
    assert!(
        targets.iter().any(|t| t.ends_with("inner/y.sh")),
        "{result}"
    );
    let recorded = result["bash_sources"].to_string();
    assert!(!recorded.contains("x.sh"), "{result}");
}

/// The `source` lines of one file record at most a budget of variable
/// names; the lines past it record that every variable is blocked.
#[test]
fn source_lines_record_at_most_the_site_budget() {
    use graphicle::extractors::bash::{ALL_BLOCKED, SITE_STATE_BUDGET};
    let (_dir, root) = tmp();
    let count = 400;
    let mut text = String::from("#!/bin/bash\n");
    for i in 0..count {
        text.push_str(&format!("V{i}=./d{i}\n"));
    }
    for i in 0..count {
        text.push_str(&format!(". \"$U/a{i}.sh\"\n"));
    }
    let script = write(&root.join("many.sh"), &text);
    let result = extract_bash(&script).unwrap();
    let entries = result["bash_var_sources"].as_array().unwrap();
    assert_eq!(entries.len(), count);
    let names = |e: &Value| {
        e["var_bases"].as_object().map_or(0, |m| m.len())
            + e["blocked_vars"].as_array().map_or(0, |b| b.len())
    };
    assert_eq!(names(&entries[0]), count);
    let total = entries.iter().map(names).sum::<usize>();
    assert!(total <= SITE_STATE_BUDGET + count, "{total}");
    let last = &entries[count - 1];
    assert!(last.get("var_bases").is_none(), "{last}");
    assert_eq!(last["blocked_vars"], json!([ALL_BLOCKED]), "{last}");
}

/// A line that records every variable as blocked binds nothing through
/// it, on either side: a folder a caller's caller gives does not pass a
/// loader's all-blocked line, and an all-blocked `source` line is not
/// bound.
#[test]
fn all_blocked_line_binds_nothing() {
    let (_dir, root) = tmp();
    let a_target = write(&root.join("a/target.sh"), "t_fn() { :; }\n");
    let shared = write(&root.join("shared.sh"), ". \"$ROOT/target.sh\"\n");
    let top = write(&root.join("top.sh"), "#!/usr/bin/env bash\n");
    let c1 = write(&root.join("c1.sh"), "#!/usr/bin/env bash\n");
    let a = root.join("a").display().to_string();
    let run = |loader: Value, var_source: Value| {
        resolve_bash_source_edges(
            &[
                file(
                    json!([{"target_path": "./c1.sh", "var_bases": {"ROOT": a}}]),
                    json!([]),
                ),
                file(loader, json!([])),
                file(json!([]), var_source),
                file(json!([]), json!([])),
            ],
            &[top.clone(), c1.clone(), shared.clone(), a_target.clone()],
            &root,
            &[],
        )
        .unwrap()
    };
    let var = json!([{"var_name": "ROOT", "suffix": "target.sh", "dirname": false}]);
    let bound = run(json!([{"target_path": "./shared.sh"}]), var.clone());
    assert!(has_edge(&bound, "shared", Some("a_target")), "{bound:?}");
    let loader_blocked = run(
        json!([{"target_path": "./shared.sh", "blocked_vars": ["*"]}]),
        var.clone(),
    );
    assert!(
        !has_edge(&loader_blocked, "shared", Some("a_target")),
        "{loader_blocked:?}"
    );
    let line_blocked = run(
        json!([{"target_path": "./shared.sh"}]),
        json!([{"var_name": "ROOT", "suffix": "target.sh", "dirname": false, "blocked_vars": ["*"]}]),
    );
    assert!(
        !has_edge(&line_blocked, "shared", Some("a_target")),
        "{line_blocked:?}"
    );
}

/// A chain of scripts, each sourcing the next through a folder only the
/// first sets, binds link by link to its end.
#[test]
fn long_caller_var_chain_binds_to_its_end() {
    let (_dir, root) = tmp();
    let length = 40;
    let mut files = vec![write(
        &root.join("main.sh"),
        "#!/bin/bash\nROOT=./lib\nsource ./lib/b0.sh\n",
    )];
    files.push(write(
        &root.join("lib/b0.sh"),
        "source \"$ROOT/sub/b1.sh\"\n",
    ));
    for k in 1..length {
        files.push(write(
            &root.join(format!("lib/sub/b{k}.sh")),
            &format!("source \"$ROOT/sub/b{}.sh\"\nf{k}() {{ :; }}\n", k + 1),
        ));
    }
    let result = extract(&files, &options(&root, root.clone())).unwrap();
    let imports = imports_of(&result);
    for k in 1..length - 1 {
        assert!(
            imports.contains(&pair(
                &format!("lib_sub_b{k}"),
                &format!("lib_sub_b{}", k + 1)
            )),
            "{k}: {imports:?}"
        );
    }
}
