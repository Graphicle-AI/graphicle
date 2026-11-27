// Adapted from Graphify 0.9.115, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_unc_probe_guard.py
//! Bash extraction does not look at a path a script names when it is a UNC
//! path or, with a scan root, outside the scanned tree (GHSA-g6c9-j4vm-mwq4).
//! On Unix `//x` is the local path `/x`, so a real file reached that way
//! shows the check comes before any look.
use graphicle::extractors::bash::extract_bash;
use graphicle::extractors::markdown::enter_scan_root;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn targets(result: &Value) -> Vec<String> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| ["imports_from", "calls", "invokes"].contains(&e["relation"].as_str().unwrap()))
        .filter_map(|e| e["target_file"].as_str().map(str::to_string))
        .collect()
}

fn linked(result: &Value, file: &Path) -> bool {
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    targets(result).iter().any(|t| t.ends_with(&name))
}

fn tree() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("project")).unwrap();
    (dir, base)
}

/// Without a scan root (a direct call), a `source` or script path spelled
/// as a UNC path is refused, while the same file named plainly is linked.
#[cfg(unix)]
#[test]
fn unc_spellings_are_not_followed() {
    let (_dir, base) = tree();
    let project = base.join("project");
    let lib = project.join("lib.sh");
    std::fs::write(&lib, "helper() { :; }\n").unwrap();
    let tool = project.join("tool.py");
    std::fs::write(&tool, "print(1)\n").unwrap();
    let unc = |file: &Path| format!("/{}", file.display());
    let script = project.join("run.sh");
    for line in [
        format!("source {}", unc(&lib)),
        format!(". {}", unc(&lib)),
        format!("bash {}", unc(&lib)),
        format!("python3 {}", unc(&tool)),
    ] {
        std::fs::write(&script, format!("#!/bin/bash\n{line}\n")).unwrap();
        let result = extract_bash(&script).unwrap();
        assert!(
            !linked(&result, &lib) && !linked(&result, &tool),
            "{line}: {result}"
        );
    }
    std::fs::write(&script, "#!/bin/bash\nsource ./lib.sh\npython3 tool.py\n").unwrap();
    let result = extract_bash(&script).unwrap();
    assert!(linked(&result, &lib) && linked(&result, &tool), "{result}");
}

/// With a scan root, a script's paths must stay inside the scanned tree:
/// files beside the tree are not linked, files inside it are.
#[test]
fn paths_outside_the_scanned_tree_are_not_followed() {
    let (_dir, base) = tree();
    let project = base.join("project");
    std::fs::write(base.join("outside.sh"), "helper() { :; }\n").unwrap();
    std::fs::write(base.join("outside.py"), "print(1)\n").unwrap();
    std::fs::write(project.join("lib.sh"), "helper() { :; }\n").unwrap();
    std::fs::write(project.join("tool.py"), "print(1)\n").unwrap();
    let script = project.join("run.sh");
    std::fs::write(
        &script,
        "#!/bin/bash\n\
         source ../outside.sh\n\
         bash ../outside.sh\n\
         python3 ../outside.py\n\
         source ./lib.sh\n\
         python3 tool.py\n",
    )
    .unwrap();
    // The scan root extraction sets for each file (`extract_file`).
    let _root = enter_scan_root(Some(&project));
    let result = extract_bash(&script).unwrap();
    assert!(!linked(&result, &base.join("outside.sh")), "{result}");
    assert!(!linked(&result, &base.join("outside.py")), "{result}");
    assert!(linked(&result, &project.join("lib.sh")), "{result}");
    assert!(linked(&result, &project.join("tool.py")), "{result}");
}

/// A file in the scanned tree that is a symbolic link to another machine is
/// not followed: a script's `source` line naming it is not linked, while a
/// plain file beside it is.
#[cfg(unix)]
#[test]
fn a_link_to_another_machine_is_not_followed() {
    let (_dir, base) = tree();
    let project = base.join("project");
    let real = base.join("real.sh");
    std::fs::write(&real, "helper() { :; }\n").unwrap();
    std::os::unix::fs::symlink(format!("/{}", real.display()), project.join("lib.sh")).unwrap();
    std::fs::write(project.join("plain.sh"), "other() { :; }\n").unwrap();
    let script = project.join("run.sh");
    std::fs::write(
        &script,
        "#!/bin/bash\nsource ./lib.sh\nsource ./plain.sh\n",
    )
    .unwrap();
    let _root = enter_scan_root(Some(&project));
    let result = extract_bash(&script).unwrap();
    assert!(!linked(&result, &project.join("lib.sh")), "{result}");
    assert!(linked(&result, &project.join("plain.sh")), "{result}");
}

/// A solution's project path spelled as a UNC path is not resolved or read,
/// and no record names it as a file afterwards, when the passes after
/// extraction run without the extractor's own scan root.
#[cfg(unix)]
#[test]
fn a_solution_project_on_another_machine_is_not_followed() {
    graphicle::rcfile::set_language_overrides(None);
    let (_dir, base) = tree();
    let project = base.join("project");
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let csproj = outside.join("x.csproj");
    std::fs::write(&csproj, "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n").unwrap();
    let slnx = project.join("app.slnx");
    let solution = format!(
        "<Solution>\n  <Project Path=\"/{}\" />\n</Solution>\n",
        csproj.display()
    );
    std::fs::write(&slnx, solution).unwrap();
    let result = graphicle::api::extract(
        std::slice::from_ref(&slnx),
        &graphicle::api::ExtractOptions {
            root: Some(project.clone()),
            cache_root: Some(project.join("graphify-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let outside_text = csproj.display().to_string();
    let mut files = vec![];
    let nodes = result["nodes"].as_array().unwrap();
    for item in nodes.iter().chain(result["edges"].as_array().unwrap()) {
        for key in ["source_file", "target_file"] {
            if let Some(value) = item[key].as_str() {
                files.push(value.to_string());
            }
        }
    }
    assert!(files.iter().any(|f| f.ends_with("app.slnx")), "{result}");
    assert!(
        files
            .iter()
            .all(|f| !f.starts_with("//") && !f.ends_with(&outside_text)),
        "{result}"
    );
}
