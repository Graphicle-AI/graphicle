//! What a project file or a view leads to is read under the rules of the
//! scan: a code-behind file or a view model behind a link that leads out of
//! the folder being extracted is left out, and one behind a link that stays
//! inside is read as before.
#![cfg(unix)]
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::os::unix::fs::symlink;
use std::path::Path;

const VIEW: &str =
    r#"<Window x:Class="App.MainWindow" xmlns:x="x"><Button Click="Pressed"/></Window>"#;
const CODE: &str = "namespace App { public class MainWindow { void Pressed(object sender, RoutedEventArgs e) {} } }\n";
const MODEL: &str =
    "namespace App { public class MainViewModel { public int Secret { get; set; } } }\n";

fn labels(root: &Path) -> Vec<String> {
    let out: Value = extract(
        &[root.join("MainWindow.xaml")],
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            use_cache: false,
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    out["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["label"].as_str())
        .map(str::to_string)
        .collect()
}

#[test]
fn a_view_reads_no_code_behind_a_link_out_of_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, outside) = (base.join("project"), base.join("outside"));
    std::fs::create_dir_all(root.join("code")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("MainWindow.xaml"), VIEW).unwrap();
    std::fs::write(root.join("App.csproj"), "<Project/>").unwrap();
    std::fs::write(outside.join("code.cs"), CODE).unwrap();
    std::fs::write(outside.join("model.cs"), MODEL).unwrap();
    std::fs::write(root.join("code/code.txt"), CODE).unwrap();
    std::fs::write(root.join("code/model.txt"), MODEL).unwrap();

    symlink(outside.join("code.cs"), root.join("MainWindow.xaml.cs")).unwrap();
    symlink(outside.join("model.cs"), root.join("Model.cs")).unwrap();
    let found = labels(&root);
    assert!(!found.iter().any(|l| l == ".Pressed()"), "{found:?}");
    assert!(!found.iter().any(|l| l == "MainViewModel"), "{found:?}");

    // The same links to files of the project.
    for (link, target) in [
        ("MainWindow.xaml.cs", "code/code.txt"),
        ("Model.cs", "code/model.txt"),
    ] {
        std::fs::rename(root.join(link), base.join(link)).unwrap();
        symlink(root.join(target), root.join(link)).unwrap();
    }
    let found = labels(&root);
    assert!(found.iter().any(|l| l == ".Pressed()"), "{found:?}");
    assert!(found.iter().any(|l| l == "MainViewModel"), "{found:?}");
}
