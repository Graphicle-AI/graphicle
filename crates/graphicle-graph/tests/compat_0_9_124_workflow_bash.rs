// Adapted from Graphify 0.9.124 (4af12777, #5603), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_yaml_extraction.py
//! GitHub Actions: the Bash `run:` steps of a workflow job or a composite
//! action are read as Bash, anchored at the step's working directory with
//! GITHUB_WORKSPACE at the repository root, and give the workflow file
//! edges to the scripts they run, invoke and source. Non-Bash shells,
//! Windows or unknown runners, expressions and paths outside the tree give
//! nothing.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::markdown::enter_scan_root;
use graphicle::extractors::yaml_config::extract_yaml;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn options(root: &Path) -> ExtractOptions {
    ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.to_path_buf()),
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

fn edges4(result: &Value) -> BTreeSet<(String, String, String, String)> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                s(&e["source"]),
                s(&e["relation"]),
                s(&e["target"]),
                s(&e["source_location"]),
            )
        })
        .collect()
}

fn e4(a: &str, b: &str, c: &str, d: &str) -> (String, String, String, String) {
    (a.into(), b.into(), c.into(), d.into())
}

fn call_lines(result: &Value, target: &str) -> Vec<String> {
    let mut lines = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && e["target"] == target)
        .map(|e| s(&e["source_location"]))
        .collect::<Vec<_>>();
    lines.sort();
    lines
}

fn script_edges(result: &Value) -> Vec<Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] != "contains")
        .cloned()
        .collect()
}

#[test]
fn github_workflow_run_steps_emit_script_edges() {
    let (_dir, root) = tmp();
    let ci = write(
        &root.join(".github/workflows/ci.yml"),
        "name: ci\n\
         on: push\n\
         jobs:\n  check:\n    runs-on: ubuntu-latest\n    steps:\n\
         \x20     - run: bash scripts/check.sh\n\
         \x20     - run: ./scripts/lint\n",
    );
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho checked\n",
    );
    let lint = write(
        &root.join("scripts/lint"),
        "#!/usr/bin/env bash\necho linted\n",
    );
    let result = extract(&[ci, check, lint], &options(&root)).unwrap();
    let edges = edges4(&result);
    assert!(
        edges.contains(&e4(
            "github_workflows_ci",
            "calls",
            "scripts_check_sh__entry",
            "L7"
        )),
        "{edges:?}"
    );
    assert!(
        edges.contains(&e4(
            "github_workflows_ci",
            "calls",
            "scripts_lint__entry",
            "L8"
        )),
        "{edges:?}"
    );
    let mut data = result.clone();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    let graph = graphicle::build_from_json(&mut data, true, None, &mut diagnostics).unwrap();
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    for seed in ["scripts_check", "scripts_lint"] {
        let hits = graphicle::affected::affected_nodes(&graph, seed, &relations, 2)
            .unwrap()
            .into_iter()
            .map(|h| h.node_id)
            .collect::<BTreeSet<_>>();
        assert!(hits.contains("github_workflows_ci"), "{seed}: {hits:?}");
    }
}

#[test]
fn github_workflow_multiline_flags_working_dir_and_source() {
    let (_dir, root) = tmp();
    let ci = write(
        &root.join(".github/workflows/ci.yml"),
        "name: ci\n\
         on: push\n\
         defaults:\n  run:\n    working-directory: sub\n\
         jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n\
         \x20     - working-directory: .\n\
         \x20       run: |\n\
         \x20         bash -euo pipefail scripts/check.sh\n\
         \x20         bash -c 'scripts/skip.sh'\n\
         \x20         bash -s scripts/skip_s.sh\n\
         \x20         \"$GITHUB_WORKSPACE/scripts/lint\"\n\
         \x20         python3 scripts/verify.py\n\
         \x20         source scripts/lib.sh\n\
         \x20         lib_helper\n\
         \x20     - run: ./inner.sh\n\
         \x20     - working-directory: .\n\
         \x20       run: lib_helper\n",
    );
    let files = vec![
        ci,
        write(
            &root.join("scripts/check.sh"),
            "#!/usr/bin/env bash\necho ok\n",
        ),
        write(
            &root.join("scripts/skip.sh"),
            "#!/usr/bin/env bash\necho skip\n",
        ),
        write(
            &root.join("scripts/skip_s.sh"),
            "#!/usr/bin/env bash\necho skip_s\n",
        ),
        write(
            &root.join("scripts/lint"),
            "#!/usr/bin/env bash\necho lint\n",
        ),
        write(&root.join("scripts/verify.py"), "print('ok')\n"),
        write(
            &root.join("scripts/lib.sh"),
            "lib_helper() { echo helper; }\n",
        ),
        write(
            &root.join("sub/inner.sh"),
            "#!/usr/bin/env bash\necho inner\n",
        ),
    ];
    let result = extract(&files, &options(&root)).unwrap();
    let edges = edges4(&result);
    let ci = "github_workflows_ci";
    for expected in [
        e4(ci, "calls", "scripts_check_sh__entry", "L12"),
        e4(ci, "calls", "scripts_lint__entry", "L15"),
        e4(ci, "invokes", "scripts_verify", "L16"),
        e4(ci, "imports_from", "scripts_lib", "L17"),
        e4(ci, "calls", "scripts_lib_lib_helper", "L18"),
        e4(ci, "calls", "sub_inner_sh__entry", "L19"),
    ] {
        assert!(edges.contains(&expected), "{expected:?} not in {edges:?}");
    }
    assert!(
        !edges.iter().any(|(src, _, tgt, _)| src == ci
            && ["scripts_skip_sh__entry", "scripts_skip_s_sh__entry"].contains(&tgt.as_str())),
        "{edges:?}"
    );
    // A later step without `source` does not inherit the earlier step's.
    assert!(
        !edges.contains(&e4(ci, "calls", "scripts_lib_lib_helper", "L21")),
        "{edges:?}"
    );
}

#[test]
fn github_workflow_bash_features_and_sibling_calls() {
    let (_dir, root) = tmp();
    let ci = write(
        &root.join(".github/workflows/v8_features.yml"),
        "name: v8\n\
         on: push\n\
         jobs:\n  verify:\n    runs-on: ubuntu-latest\n    steps:\n\
         \x20     - run: |\n\
         \x20         SCRIPTS=\"$(cd \"$(dirname \"$0\")\" && pwd)/scripts\"\n\
         \x20         bash \"$(dirname \"$0\")/scripts/check.sh\"\n\
         \x20         \"$SCRIPTS/lint\"\n\
         \x20         . \"$(cd \"$(dirname \"$0\")\" && pwd)/scripts/lib_a.sh\"\n\
         \x20         source \"$SCRIPTS/lib_b.sh\"\n\
         \x20         echo \"$(from_a)\"\n",
    );
    let files = vec![
        ci,
        write(
            &root.join("scripts/check.sh"),
            "#!/usr/bin/env bash\necho ok\n",
        ),
        write(
            &root.join("scripts/lint"),
            "#!/usr/bin/env bash\necho lint\n",
        ),
        write(&root.join("scripts/lib_a.sh"), "from_a() { from_b; }\n"),
        write(&root.join("scripts/lib_b.sh"), "from_b() { echo b; }\n"),
    ];
    let result = extract(&files, &options(&root)).unwrap();
    let edges = edges4(&result);
    let wf = "github_workflows_v8_features";
    for expected in [
        e4(wf, "calls", "scripts_check_sh__entry", "L9"),
        e4(wf, "calls", "scripts_lint__entry", "L10"),
        e4(wf, "imports_from", "scripts_lib_a", "L11"),
        e4(wf, "imports_from", "scripts_lib_b", "L12"),
        e4(wf, "calls", "scripts_lib_a_from_a", "L13"),
        e4(
            "scripts_lib_a_from_a",
            "calls",
            "scripts_lib_b_from_b",
            "L1",
        ),
    ] {
        assert!(edges.contains(&expected), "{expected:?} not in {edges:?}");
    }
}

#[test]
fn github_workflow_shell_and_runner_gates() {
    let (_dir, root) = tmp();
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let ci = write(
        &root.join(".github/workflows/ci.yml"),
        "name: shells\n\
         on: push\n\
         jobs:\n  linux:\n    runs-on: ubuntu-latest\n    steps:\n\
         \x20     - shell: pwsh\n        run: bash scripts/check.sh\n\
         \x20     - shell: python\n        run: ./scripts/check.sh\n\
         \x20     - shell: bash -eo pipefail {0}\n        run: scripts/check.sh\n\
         \x20     - shell: /usr/bin/env bash\n        run: bash scripts/check.sh\n\
         \x20     - shell: ${{ matrix.shell }}\n        run: bash scripts/check.sh\n\
         \x20 win:\n    runs-on: windows-latest\n    steps:\n\
         \x20     - run: bash scripts/check.sh\n\
         \x20 win_list:\n    runs-on: [self-hosted, windows-2022]\n    steps:\n\
         \x20     - run: bash scripts/check.sh\n\
         \x20 win_explicit_bash:\n    runs-on: windows-latest\n    steps:\n\
         \x20     - shell: bash\n        run: ./scripts/check.sh\n\
         \x20 default_pwsh:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: pwsh\n    steps:\n\
         \x20     - run: bash scripts/check.sh\n",
    );
    let result = extract(&[ci, check], &options(&root)).unwrap();
    assert_eq!(
        call_lines(&result, "scripts_check_sh__entry"),
        ["L12", "L14", "L29"],
        "{}",
        result["edges"]
    );
}

#[test]
fn github_workflow_fail_closed_and_security() {
    let (_dir, base) = tmp();
    let repo = base.join("repo");
    let scripts = repo.join("scripts");
    let outside = write(&base.join("outside.sh"), "echo outside\n");
    write(&scripts.join("check.sh"), "#!/usr/bin/env bash\necho ok\n");
    write(&scripts.join("lib.sh"), "helper() { echo ok; }\n");
    write(&scripts.join("lint"), "#!/usr/bin/env bash\necho lint\n");
    write(&scripts.join("verify.py"), "print('ok')\n");
    write(&scripts.join("notes.txt"), "not a script\n");
    write(&scripts.join("plain"), "no shebang here\n");
    let outside_name = outside.file_name().unwrap().to_string_lossy().into_owned();
    // On Unix `//x` is the local `/x`: a real file reached through it
    // shows the UNC refusal comes before any look.
    let unc_check = format!("/{}", scripts.join("check.sh").display());
    let ci = write(
        &repo.join(".github/workflows/sec.yml"),
        &format!(
            "name: sec\n\
             on: push\n\
             jobs:\n  check:\n    runs-on: ubuntu-latest\n    steps:\n\
             \x20     - run: bash ${{{{ inputs.dir }}}}scripts/check.sh\n\
             \x20     - run: 'bash \"${{{{ github.workspace }}}}/scripts/check.sh\"'\n\
             \x20     - run: '\"${{{{ github.workspace }}}}/scripts/check.sh\"'\n\
             \x20     - run: 'source \"${{{{ inputs.dir }}}}/scripts/lib.sh\"'\n\
             \x20     - run: '\"${{{{ matrix.py }}}}\" scripts/verify.py'\n\
             \x20     - run: |\n\
             \x20         GITHUB_WORKSPACE=$DYNAMIC\n\
             \x20         \"$GITHUB_WORKSPACE/scripts/lint\"\n\
             \x20         source \"$GITHUB_WORKSPACE/scripts/lib.sh\"\n\
             \x20     - run: 'source \"$GITHUB_WORKSPACE/../{outside_name}\"'\n\
             \x20     - run: |\n\
             \x20         echo \"${{{{\n\
             \x20           matrix.os\n\
             \x20         }}}}\"\n\
             \x20         ./scripts/lint\n\
             \x20     - run: bash ../{outside_name}\n\
             \x20     - run: bash {unc_check}\n\
             \x20     - run: source {unc_check}\n\
             \x20     - run: ./scripts/notes.txt\n\
             \x20     - run: ./scripts/plain\n\
             \x20     - run: bash lint\n\
             \x20     - run: bash scripts/missing.sh\n\
             \x20     - run: '# bash scripts/check.sh'\n\
             \x20     - working-directory: ..\n\
             \x20       run: bash ./{outside_name}\n\
             \x20     - working-directory: ${{{{ matrix.dir }}}}\n\
             \x20       run: bash scripts/check.sh\n"
        ),
    );
    let non_wf = write(
        &repo.join("deploy.yml"),
        "jobs:\n  x:\n    steps:\n      - run: bash scripts/check.sh\n",
    );
    let (wf_res, non_wf_res) = {
        let _root = enter_scan_root(Some(&repo));
        (extract_yaml(&ci), extract_yaml(&non_wf))
    };
    assert!(wf_res.get("error").is_none(), "{wf_res}");
    assert!(non_wf_res.get("error").is_none(), "{non_wf_res}");
    let found = script_edges(&wf_res);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["source_location"], "L21");
    assert_eq!(
        Path::new(&s(&found[0]["target_file"]))
            .canonicalize()
            .unwrap(),
        scripts.join("lint").canonicalize().unwrap()
    );
    assert!(script_edges(&non_wf_res).is_empty(), "{non_wf_res}");
}

#[test]
fn composite_action_run_steps_and_non_composite_action() {
    let (_dir, root) = tmp();
    let action = write(
        &root.join(".github/actions/check/action.yml"),
        "name: Check\n\
         runs:\n  using: composite\n  steps:\n\
         \x20   - shell: bash\n      run: bash scripts/check.sh\n\
         \x20   - shell: pwsh\n      run: bash scripts/skip.sh\n\
         \x20   - run: bash scripts/skip.sh\n",
    );
    let node_action = write(
        &root.join(".github/actions/node_act/action.yaml"),
        "name: NodeAct\n\
         runs:\n  using: node20\n  main: index.js\n  steps:\n\
         \x20   - shell: bash\n      run: bash scripts/check.sh\n",
    );
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let skip = write(
        &root.join("scripts/skip.sh"),
        "#!/usr/bin/env bash\necho skip\n",
    );
    let result = extract(&[action, node_action, check, skip], &options(&root)).unwrap();
    let calls = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["source"], "github_actions_check_action");
    assert_eq!(calls[0]["target"], "scripts_check_sh__entry");
    assert_eq!(calls[0]["source_location"], "L6");
}

#[test]
fn composite_action_outside_github_dir() {
    let (_dir, root) = tmp();
    let action = write(
        &root.join("actions/my-action/action.yml"),
        "name: CustomAction\n\
         runs:\n  using: composite\n  steps:\n\
         \x20   - shell: bash\n      run: bash scripts/check.sh\n",
    );
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let result = extract(&[action, check], &options(&root)).unwrap();
    let calls = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["source"], "actions_my_action_action");
    assert_eq!(calls[0]["target"], "scripts_check_sh__entry");
    assert_eq!(calls[0]["source_location"], "L6");
}

const CI_WITH_SOURCE: &str = "name: ci\non: push\njobs:\n  check:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          bash scripts/check.sh\n          source scripts/lib.sh\n          lib_fn\n";

/// Upstream calls this through a relative path after changing the working
/// folder; a test binary runs tests in parallel, so the absolute path is
/// used. Reading twice gives the same result, and the sourced file is
/// recorded by its resolved path.
#[test]
fn github_workflow_parses_in_memory() {
    let (_dir, root) = tmp();
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let lib = write(&root.join("scripts/lib.sh"), "lib_fn() { echo lib; }\n");
    let ci = write(&root.join(".github/workflows/ci.yml"), CI_WITH_SOURCE);
    let first = extract_yaml(&ci);
    let second = extract_yaml(&ci);
    assert_eq!(first, second);
    let invocations = script_edges(&first)
        .into_iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (s(&e["source_location"]), s(&e["target_file"])))
        .collect::<Vec<_>>();
    assert_eq!(
        invocations,
        [("L8".to_string(), check.display().to_string())],
        "{first}"
    );
    let sources = first["bash_sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            Path::new(s["target_path"].as_str().unwrap())
                .canonicalize()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(sources, [lib.canonicalize().unwrap()]);
}

#[test]
fn github_workflow_extract_pipeline_resolves_sourced_calls() {
    let (_dir, root) = tmp();
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let lib = write(&root.join("scripts/lib.sh"), "lib_fn() { echo lib; }\n");
    let ci = write(&root.join(".github/workflows/ci.yml"), CI_WITH_SOURCE);
    let full = extract(&[ci, check, lib], &options(&root)).unwrap();
    let edges = edges4(&full);
    let ci = "github_workflows_ci";
    for expected in [
        e4(ci, "calls", "scripts_check_sh__entry", "L8"),
        e4(ci, "imports_from", "scripts_lib", "L9"),
        e4(ci, "calls", "scripts_lib_lib_fn", "L10"),
    ] {
        assert!(edges.contains(&expected), "{expected:?} not in {edges:?}");
    }
}

#[test]
fn github_workflow_bash_shopt_flag_o() {
    let (_dir, root) = tmp();
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let ci = write(
        &root.join(".github/workflows/shopt.yml"),
        "name: shopt\n\
         on: push\n\
         jobs:\n  check:\n    runs-on: ubuntu-latest\n    steps:\n\
         \x20     - run: bash -O extglob scripts/check.sh\n\
         \x20     - run: bash +O nullglob scripts/check.sh\n\
         \x20     - run: bash -O extglob\n",
    );
    let res = extract_yaml(&ci);
    let found = script_edges(&res)
        .iter()
        .map(|e| {
            (
                s(&e["source_location"]),
                Path::new(&s(&e["target_file"])).canonicalize().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let check = check.canonicalize().unwrap();
    assert_eq!(
        found,
        [("L7".to_string(), check.clone()), ("L8".to_string(), check)]
    );
}

#[test]
fn github_workflow_unknown_or_matrix_runs_on_skips_default_bash() {
    let (_dir, root) = tmp();
    let check = write(
        &root.join("scripts/check.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    );
    let ci = write(
        &root.join(".github/workflows/matrix.yml"),
        "name: matrix\n\
         on: push\n\
         jobs:\n\
         \x20 matrix_scalar:\n    runs-on: ${{ matrix.os }}\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 matrix_seq:\n    runs-on: [self-hosted, \"${{ matrix.os }}\"]\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 matrix_explicit_bash:\n    runs-on: ${{ matrix.os }}\n    steps:\n      - shell: bash\n        run: ./scripts/check.sh\n\
         \x20 matrix_default_bash:\n    runs-on: ${{ matrix.os }}\n    defaults:\n      run:\n        shell: bash\n    steps:\n      - run: ./scripts/check.sh\n\
         \x20 matrix_obj_expr:\n    runs-on:\n      group: runners\n      labels: ${{ matrix.labels }}\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 matrix_obj_win:\n    runs-on:\n      group: runners\n      labels: windows-latest\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 matrix_obj_linux:\n    runs-on:\n      group: runners\n      labels: [self-hosted, linux]\n    steps:\n      - run: ./scripts/check.sh\n\
         \x20 bare_self_hosted:\n    runs-on: self-hosted\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 arch_only_self_hosted:\n    runs-on: [self-hosted, x64]\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 partial_expr:\n    runs-on: ubuntu-${{ matrix.ver }}\n    steps:\n      - run: bash scripts/check.sh\n\
         \x20 missing_runs_on:\n    steps:\n      - run: bash scripts/check.sh\n",
    );
    let result = extract(&[ci, check], &options(&root)).unwrap();
    assert_eq!(
        call_lines(&result, "scripts_check_sh__entry"),
        ["L16", "L23", "L41"],
        "{}",
        result["edges"]
    );
}

#[test]
fn gha_expressions_are_neutralized_keeping_lines() {
    use graphicle::extractors::bash::neutralize_gha_expressions as n;
    assert_eq!(n("a ${{ x }} b"), "a ${__GHA_EXPR__} b");
    assert_eq!(n("${{\n x\n}}\nz"), "${__GHA_EXPR__}\n\n\nz");
    assert_eq!(n("${{ 'a}}b' }}c"), "${__GHA_EXPR__}c");
    assert_eq!(n("plain"), "plain");
}
