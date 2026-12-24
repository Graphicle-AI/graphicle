//! A folder in the output folder can come with the repository, as a link to
//! a folder elsewhere too. Nothing is written or removed through such a
//! link; a folder the user names, and an output folder the user keeps
//! elsewhere through a link, are used as before.
#![cfg(unix)]
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, SystemTime},
};

struct Project {
    dir: tempfile::TempDir,
}
impl Project {
    /// `repo/.graphicle` with a graph of one community, and `elsewhere`, a
    /// folder of the user's with a note, a page called as the community and
    /// an old file.
    fn new() -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let out = project.out();
        fs::create_dir_all(&out).unwrap();
        let node = |id: &str| json!({"id": id, "label": id, "source_file": "a.py", "file_type": "code", "community": 0});
        fs::write(
            out.join("graph.json"),
            json!({"directed": false, "multigraph": false, "graph": {},
                "nodes": [node("alpha"), node("beta")],
                "links": [{"source": "alpha", "target": "beta", "relation": "calls", "confidence": "EXTRACTED"}]})
            .to_string(),
        )
        .unwrap();
        fs::write(out.join(".graphicle_labels.json"), r#"{"0": "NOTES"}"#).unwrap();
        let elsewhere = project.elsewhere();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("NOTES.md"), "mine").unwrap();
        fs::write(elsewhere.join("other.md"), "mine too").unwrap();
        let old = fs::File::create(elsewhere.join("old")).unwrap();
        old.set_modified(SystemTime::now() - Duration::from_secs(3 * 86400))
            .unwrap();
        project
    }
    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }
    fn out(&self) -> PathBuf {
        self.repo().join(".graphicle")
    }
    fn elsewhere(&self) -> PathBuf {
        self.dir.path().join("elsewhere")
    }
    fn run(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
            .args(args)
            .current_dir(self.repo())
            .env("HOME", self.dir.path())
            .env_remove("GRAPHICLE_OUT")
            .env("GRAPHICLE_NO_AUTO_REFRESH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }
    fn hook(&self) -> Output {
        self.run(
            &["hook-guard", "search"],
            &json!({"session_id": "s1", "tool_input": {"command": "grep -rn foo ."}}).to_string(),
        )
    }
    /// `elsewhere` is as [`Self::new`] made it.
    fn assert_untouched(&self) {
        assert_eq!(names(&self.elsewhere()), ["NOTES.md", "old", "other.md"]);
        assert_eq!(read(&self.elsewhere().join("NOTES.md")), "mine");
    }
}
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}
fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn hook_markers_are_not_kept_through_a_link() {
    for link in ["cache/hook_sessions", "cache"] {
        let project = Project::new();
        let link = project.out().join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(project.elsewhere(), &link).unwrap();
        let out = project.hook();
        assert!(out.status.success(), "{}", text(&out));
        project.assert_untouched();
    }
}

#[test]
fn clearing_old_hook_markers_leaves_other_files() {
    let project = Project::new();
    let markers = project.out().join("cache/hook_sessions");
    fs::create_dir_all(&markers).unwrap();
    for name in ["old.nudges", "old.denied", "notes.txt"] {
        fs::File::create(markers.join(name))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3 * 86400))
            .unwrap();
    }
    let out = project.hook();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        names(&markers),
        ["notes.txt", "s1.nudges"],
        "{}",
        text(&out)
    );
}

#[test]
fn a_query_stamp_is_not_written_through_a_link() {
    let project = Project::new();
    symlink(project.elsewhere(), project.out().join("cache")).unwrap();
    let out = project.run(&["query", "alpha"], "");
    assert!(out.status.success(), "{}", text(&out));
    let elsewhere = project.elsewhere();
    assert!(!elsewhere.join("last_query_stamp").exists());
    assert_eq!(read(&elsewhere.join("NOTES.md")), "mine");
}

#[test]
fn the_wiki_and_the_vault_are_not_written_through_a_link() {
    for folder in ["wiki", "obsidian"] {
        let project = Project::new();
        symlink(project.elsewhere(), project.out().join(folder)).unwrap();
        let out = project.run(&["export", folder], "");
        project.assert_untouched();
        assert!(!out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("is a symbolic link"), "{}", text(&out));
    }
}

#[test]
fn the_wiki_removes_only_its_own_old_articles() {
    let project = Project::new();
    let wiki = project.out().join("wiki");
    let out = project.run(&["export", "wiki"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(wiki.join("NOTES.md").exists(), "{:?}", names(&wiki));
    fs::write(wiki.join("mine.md"), "# Mine\n").unwrap();
    fs::write(
        project.out().join(".graphicle_labels.json"),
        r#"{"0": "Renamed"}"#,
    )
    .unwrap();
    let out = project.run(&["export", "wiki"], "");
    assert!(out.status.success(), "{}", text(&out));
    let names = names(&wiki);
    assert!(names.contains(&"Renamed.md".to_string()), "{names:?}");
    assert!(names.contains(&"mine.md".to_string()), "{names:?}");
    assert!(!names.contains(&"NOTES.md".to_string()), "{names:?}");
}

#[test]
fn a_folder_the_user_names_or_links_is_used() {
    // An output folder kept elsewhere through a link of the user's.
    let project = Project::new();
    let kept = project.dir.path().join("kept");
    fs::rename(project.out(), &kept).unwrap();
    symlink(&kept, project.out()).unwrap();
    let out = project.run(&["export", "wiki"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(kept.join("wiki/NOTES.md").exists());
    assert!(project.hook().status.success());
    assert!(kept.join("cache/hook_sessions/s1.nudges").exists());
    // A linked folder named with the option.
    let linked = project.repo().join("linked");
    symlink(project.elsewhere(), &linked).unwrap();
    let out = project.run(&["export", "obsidian", "--dir", "linked"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(project.elsewhere().join("graph.canvas").exists());
    assert_eq!(read(&project.elsewhere().join("other.md")), "mine too");
}
