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
    std::fs::write(&script, "#!/bin/bash\nsource ./lib.sh\nsource ./plain.sh\n").unwrap();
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

/// Graphify 0.9.115: members of one impl type whose names fold to one id
/// (`foo` / `_foo`, `e` / `E`) each get their own node, and each keeps its
/// own calls.
#[test]
fn rust_colliding_impl_members_get_their_own_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("lib.rs");
    std::fs::write(
        &path,
        "pub struct S;\nfn a() {}\nfn b() {}\nimpl S {\n    pub fn foo(&self) { a(); }\n    fn _foo(&self) { b(); }\n    const E: u8 = 1;\n    const e: u8 = 2;\n}\n",
    )
    .unwrap();
    let r = graphicle::extractors::rust::extract_rust(&path);
    let nodes = r["nodes"].as_array().unwrap();
    let id = |label: &str| {
        let found = nodes
            .iter()
            .filter(|n| n["label"] == label)
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{label}: {nodes:?}");
        found[0].clone()
    };
    assert_ne!(id(".foo()"), id("._foo()"));
    assert_ne!(id(".E"), id(".e"));
    let calls = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert!(calls.contains(&(id(".foo()"), id("a()"))), "{calls:?}");
    assert!(calls.contains(&(id("._foo()"), id("b()"))), "{calls:?}");
}

// --- C# `Audio.Instance.Click()` (Graphify 0.9.115, #5376) ----------------

fn csharp(files: &[(&str, &str)]) -> serde_json::Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<_>>();
    graphicle::api::extract(
        &paths,
        &graphicle::api::ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn find_id(r: &serde_json::Value, label: &str, id_contains: &str) -> String {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["id"].as_str().unwrap().contains(id_contains))
        .unwrap_or_else(|| panic!("{label} {id_contains}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn has_call(r: &serde_json::Value, a: &str, b: &str) -> bool {
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["relation"] == "calls" && e["source"] == a && e["target"] == b)
}

const AUDIO: &str = "public class Audio\n{\n    public static Audio Instance { get; private set; }\n    public void Click() { }\n}\n";
const DECOY: &str = "public class Decoy\n{\n    public static Decoy Instance { get; private set; }\n    public void Click() { }\n}\n";

#[test]
fn csharp_static_property_receiver_resolves_in_every_form() {
    for body in [
        "Audio.Instance.Click();",
        "Audio.Instance?.Click();",
        "var a = Audio.Instance; a.Click();",
    ] {
        let menu = format!("public class Menu\n{{\n    \n    public void Run() {{ {body} }}\n}}\n");
        let r = csharp(&[("Audio.cs", AUDIO), ("Decoy.cs", DECOY), ("Menu.cs", &menu)]);
        let run = find_id(&r, ".Run()", "menu");
        assert!(
            has_call(&r, &run, &find_id(&r, ".Click()", "audio")),
            "{body}"
        );
        assert!(
            !has_call(&r, &run, &find_id(&r, ".Click()", "decoy")),
            "{body}"
        );
    }
}

#[test]
fn csharp_static_property_receiver_uses_the_declared_property_type() {
    let r = csharp(&[
        (
            "Audio.cs",
            "public class Audio\n{\n    public static Other Instance { get; private set; }\n    public void Click() { }\n}\n",
        ),
        (
            "Other.cs",
            "public class Other\n{\n    public void Click() { }\n}\n",
        ),
        (
            "Menu.cs",
            "public class Menu\n{\n    \n    public void Run() { Audio.Instance.Click(); }\n}\n",
        ),
    ]);
    let run = find_id(&r, ".Run()", "menu");
    assert!(has_call(&r, &run, &find_id(&r, ".Click()", "other")));
    assert!(!has_call(&r, &run, &find_id(&r, ".Click()", "audio")));
}

// --- PHP member calls through inherited and trait methods (#5362) ---------

#[test]
fn php_member_calls_reach_inherited_and_trait_methods() {
    let r = csharp(&[
        (
            "Base.php",
            "<?php\nclass Base {\n    public function save() {}\n    public function log() {}\n}\n",
        ),
        (
            "Loud.php",
            "<?php\ntrait Loud {\n    public function log() {}\n}\n",
        ),
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    use Loud;\n    public function run() {\n        $this->save();\n        self::log();\n    }\n}\n",
        ),
    ]);
    let run = find_id(&r, ".run()", "child");
    let base_save = find_id(&r, ".save()", "base");
    assert!(has_call(&r, &run, &base_save), "inherited method");
    // The used trait's `log` outranks the inherited one.
    assert!(
        has_call(&r, &run, &find_id(&r, ".log()", "loud")),
        "trait method"
    );
    assert!(!has_call(&r, &run, &find_id(&r, ".log()", "base")));
}

#[test]
fn php_repeat_call_sites_each_keep_an_edge() {
    let r = csharp(&[(
        "Svc.php",
        "<?php\nclass Svc {\n    public function a() {}\n    public function b() {\n        $this->a();\n        $this->a();\n    }\n}\n",
    )]);
    let (b, a) = (find_id(&r, ".b()", "svc"), find_id(&r, ".a()", "svc"));
    let lines = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && e["source"] == b.as_str() && e["target"] == a.as_str()
        })
        .map(|e| e["source_location"].as_str().unwrap_or("").to_string())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(lines.len(), 2, "{lines:?}");
}
