//! Git started in a project folder takes no program from the folder's own
//! configuration, and does not follow its files to another machine.
#![cfg(unix)]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repository(at: &Path) -> PathBuf {
    fs::create_dir_all(at).unwrap();
    git(at, &["init", "-q"]);
    fs::write(at.join("a.py"), "def a():\n    return 1\n").unwrap();
    git(at, &["add", "-A"]);
    git(at, &["commit", "-q", "-m", "one"]);
    at.canonicalize().unwrap()
}

/// A program that leaves the file `ran` beside it, and that file.
fn program(folder: &Path) -> (PathBuf, PathBuf) {
    let (path, ran) = (folder.join("program"), folder.join("ran"));
    fs::write(
        &path,
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display()),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    (path, ran)
}

/// `clone` into a folder that holds a repository already updates it with
/// `git pull`: not with a program that repository names, nor its hooks.
#[test]
fn an_existing_folder_is_not_updated_with_its_own_programs() {
    let dir = tempfile::tempdir().unwrap();
    let source = repository(&dir.path().join("source"));
    let (program, ran) = program(dir.path());
    let clone = |name: &str| {
        let at = dir.path().join(name);
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                source.to_str().unwrap(),
                at.to_str().unwrap(),
            ],
        );
        at
    };
    let named = clone("named");
    git(
        &named,
        &[
            "config",
            "remote.origin.uploadpack",
            program.to_str().unwrap(),
        ],
    );
    let hooked = clone("hooked");
    fs::create_dir_all(hooked.join(".git/hooks")).unwrap();
    fs::copy(&program, hooked.join(".git/hooks/post-merge")).unwrap();
    fs::write(source.join("b.py"), "def b():\n    return 2\n").unwrap();
    git(&source, &["add", "-A"]);
    git(&source, &["commit", "-q", "-m", "two"]);
    let update = |at: &Path| {
        let mut args = ["clone", "https://github.com/example/example", "--out"]
            .map(str::to_string)
            .to_vec();
        args.push(at.to_str().unwrap().to_string());
        let out = graphicle::cli::run(&args);
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        out.stderr
    };
    let said = update(&named);
    assert!(!ran.exists(), "the repository's program ran");
    assert!(said.contains("remote.origin.uploadpack"), "{said}");
    assert!(!named.join("b.py").exists());
    // An ordinary folder is updated; its hooks stay off.
    let said = update(&hooked);
    assert!(hooked.join("b.py").exists(), "{said}");
    assert!(!ran.exists(), "the repository's hook ran");
}

/// Two leading slashes name another machine on Windows, and the same folder
/// here, so a git that follows them shows.
#[test]
fn pull_request_commands_do_not_follow_git_files_to_another_machine() {
    let dir = tempfile::tempdir().unwrap();
    let real = repository(&dir.path().join("real"));
    let folder = dir.path().join("folder");
    fs::create_dir_all(&folder).unwrap();
    let worktrees = |cwd: &Path| {
        graphicle::prs::fetch_worktrees(&graphicle::prs::NativeCommands {
            cwd: Some(cwd.to_path_buf()),
        })
    };
    assert_eq!(worktrees(&real).len(), 1);
    fs::write(
        folder.join(".git"),
        format!("gitdir: /{}/.git\n", real.display()),
    )
    .unwrap();
    assert!(worktrees(&folder).is_empty());
}

/// A Git LFS extension is a program that Git LFS's own filter starts.
#[test]
fn a_repository_with_its_own_lfs_extension_is_read_without_git() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repository(&dir.path().join("repo"));
    let local = graphicle::path_guard::git_dir_is_local;
    for (key, value) in [
        ("filter.lfs.clean", "git-lfs clean -- %f"),
        ("filter.lfs.process", "git-lfs filter-process"),
        ("filter.lfs.required", "true"),
    ] {
        git(&repo, &["config", key, value]);
    }
    assert!(local(&repo));
    git(&repo, &["config", "lfs.extension.x.clean", "./x"]);
    assert!(!local(&repo));
}

/// `extensions.refStorage` may name the folder that holds the refs: git
/// opens it as soon as it finds the repository.
#[test]
fn refs_kept_on_another_machine_are_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repository(&dir.path().join("repo"));
    let config = repo.join(".git/config");
    let own = fs::read_to_string(&config).unwrap();
    let with = |value: &str| {
        let text = format!("{own}[extensions]\n\trefStorage = {value}\n");
        fs::write(&config, text).unwrap();
        graphicle::path_guard::git_dir_is_local(&repo)
    };
    assert!(with("files"));
    assert!(with("reftable"));
    for value in [
        "reftable:////graphicle-test.invalid/s/refs",
        "files:////graphicle-test.invalid/s/refs",
        "files://other",
    ] {
        assert!(!with(value), "{value}");
    }
}

/// `hook install` in a partial clone that has its own ssh command, as a
/// checkout with a deploy key does: asking git for its folders reads no
/// object, so the hooks are installed as before.
#[test]
fn hooks_are_installed_in_a_partial_clone_with_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repository(&dir.path().join("repo"));
    for (key, value) in [
        ("remote.origin.url", "git@example.invalid:o/r"),
        ("remote.origin.promisor", "true"),
        ("core.sshCommand", "ssh -i key"),
    ] {
        git(&repo, &["config", key, value]);
    }
    let installed = graphicle::hooks::install(&repo).unwrap();
    assert!(installed.contains("post-commit"), "{installed}");
    assert!(repo.join(".git/hooks/post-commit").is_file());
    assert_eq!(
        graphicle::export::git_head(Some(&repo)),
        Some(git(&repo, &["rev-parse", "HEAD"]))
    );
}
