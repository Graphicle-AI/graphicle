//! Mirrors the PowerShell scope-modifier tests of upstream
//! `tests/test_languages.py` (Graphify 0.9.134, #6128): `function
//! script:Write-Log` declares `Write-Log`.
mod compat133;
use compat133::*;
use graphicle::extractors::powershell::extract_powershell;
use serde_json::Value;

fn one(source: &str) -> Value {
    extract_powershell(&Corpus::new().write("mod.ps1", source))
}

fn bound(r: &Value, caller: &str, callee: &str) -> bool {
    calls(r, &format!("{caller}()"), &format!("{callee}()"))
}

#[test]
fn scope_qualified_function_is_named_without_its_scope() {
    for scope in ["global:", "script:", "local:", "private:", "SCRIPT:"] {
        let r = one(&format!(
            "function {scope}Write-Log {{ param($m) $m }}\nfunction Start-Work {{ Write-Log 'hi' }}\n"
        ));
        node(&r, "Write-Log()");
        assert!(bound(&r, "Start-Work", "Write-Log"), "{scope}");
    }
}

#[test]
fn scope_qualified_call_resolves() {
    let r = one("function Write-Log { param($m) $m }\n\
         function Start-Work { script:Write-Log 'hi' }\n\
         function Reset-Work { global:Write-Log 'hi' }\n\
         function Stop-Work { global:Get-External }\n");
    assert!(bound(&r, "Start-Work", "Write-Log"));
    assert!(bound(&r, "Reset-Work", "Write-Log"));
    let raw = r["raw_calls"].as_array().unwrap();
    assert!(raw.iter().any(|c| c["callee"] == "Get-External"), "{raw:?}");
}

const LOG: &str = "function global:Write-Log { param($m) $m }\n";
const MAIN: &str = ". .\\log.ps1\nfunction Start-Work { Write-Log 'hi' }\n";

#[test]
fn scope_qualified_function_resolves_across_files() {
    let r = run(&[("log.ps1", LOG), ("main.ps1", MAIN)]);
    assert!(bound(&r, "Start-Work", "Write-Log"));
}

/// Only a scope modifier is dropped. `function env:Write-Log` and a
/// module-qualified `Logger\Write-Log` do not name the local `Write-Log`.
#[test]
fn a_prefix_that_is_no_scope_is_kept() {
    let r = one("function env:Write-Log { 1 }\n\
         function Start-Work { Write-Log 'hi' }\n\
         function Stop-Work { Logger\\Write-Log 'hi' }\n");
    node(&r, "env:Write-Log()");
    assert!(pairs(&r, "calls").is_empty());
}

/// Run as a child script these are two functions, so neither declaration is
/// lost. A bare call reaches the script-scope one, a `global:` call the global
/// one.
#[test]
fn a_global_function_beside_a_same_named_one_stays_apart() {
    let (global, script) = ("function global:Helper { 1 }\n", "function Helper { 2 }\n");
    for decls in [[global, script], [script, global]] {
        let r = one(&format!(
            "{}function Run {{ Helper }}\nfunction RunGlobal {{ global:Helper }}\n",
            decls.concat()
        ));
        node(&r, "global:Helper()");
        node(&r, "Helper()");
        assert!(bound(&r, "Run", "Helper") && bound(&r, "RunGlobal", "global:Helper"));
        assert!(!bound(&r, "Run", "global:Helper"));
    }
}

/// A file-scope begin block runs in the script scope, unlike a function body.
#[test]
fn a_global_function_beside_one_in_a_begin_block_stays_apart() {
    let r = one("begin {\n    function global:Helper { 1 }\n    function Helper { 2 }\n}\n");
    node(&r, "global:Helper()");
    node(&r, "Helper()");
}

/// A `Helper` declared inside a function, script block or method is not
/// visible at file level, so a bare call there still reaches `function
/// global:Helper`.
#[test]
fn an_inner_function_does_not_take_a_global_functions_calls() {
    for other in [
        r#"function Wrapper { function Helper { 2 } }
"#,
        r#"Invoke-Command { function Helper { 2 } }
"#,
        r#"class C { [void] M() { function Helper { 2 } } }
"#,
    ] {
        let r = one(&format!(
            "function global:Helper {{ 1 }}\n{other}function Run {{ Helper }}\n"
        ));
        let helper = nodes(&r)
            .iter()
            .find(|n| n["source_location"] == "L1" && n["label"] != "mod.ps1")
            .unwrap();
        let targets = target_ids_from(&r, &id_of(&r, "Run()"), "calls");
        assert!(
            targets.contains(helper["id"].as_str().unwrap()),
            "{other}: {targets:?}"
        );
    }
}

/// `function script:` parses but names nothing, so it must not become `()`.
#[test]
fn a_scope_modifier_without_a_name_is_kept() {
    node(&one("function script: { 1 }\n"), "script:()");
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let edited = format!("{MAIN}# edited\n");
    matches_full_build(
        &[("log.ps1", LOG), ("main.ps1", MAIN)],
        &[
            &[("main.ps1", Some(&edited))],
            &[("main.ps1", Some("function Run { script:Write-Log 'x' }\n"))],
            &[
                (
                    "log.ps1",
                    Some("function global:Write-Log { 1 }\nfunction Write-Log { 2 }\n"),
                ),
                ("main.ps1", Some(MAIN)),
            ],
            &[("main.ps1", Some(&edited))],
        ],
    );
}
