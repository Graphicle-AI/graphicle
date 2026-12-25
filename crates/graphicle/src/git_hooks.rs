//! Freshness Git hooks (`graphicle setup`, step 5). The repository's
//! post-commit, post-merge and post-checkout hooks get a marked block that
//! runs `graphicle sync <folder> --quiet` in the background, so the project
//! follows the working tree. Existing hooks keep their own lines, the hooks
//! folder Git uses (`core.hooksPath`) is respected, and every path is quoted
//! for the shell. The block names the synced folder rather than `.`: Git
//! runs hooks at the repository's top level, and a project synced from a
//! subfolder is that subfolder's.
//!
//! Hooks are written only into the repository's own Git folder. A
//! `core.hooksPath` elsewhere (a hooks folder kept in the repository, such
//! as Husky's, or one shared by every repository) is left alone, and setup
//! prints the line to add there instead.
use crate::platform::CanonicalExt;
use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// The hooks that get the block.
pub const HOOKS: [&str; 3] = ["post-commit", "post-merge", "post-checkout"];
/// The start of the block's first line; the synced folder follows it.
const START: &str = "# graphicle-sync-start ";
/// The block's last line.
const END: &str = "# graphicle-sync-end";

/// POSIX shell quoting.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// A Git repository, as `git` reports it for a folder.
#[derive(Debug, Clone)]
pub struct Repository {
    /// The working tree's top level.
    pub root: PathBuf,
    /// The hooks folder Git runs, when it is the repository's own; else
    /// why the hooks are not written there.
    pub hooks: std::result::Result<PathBuf, String>,
}

/// `git -C folder <args>`'s output with its record terminator removed, when
/// it succeeds with one nonempty line.
pub(crate) fn git(folder: &Path, args: &[&str]) -> Option<String> {
    // Not in a checkout whose git files lead git to another machine
    // (GHSA-g6c9-j4vm-mwq4).
    if !graphicle::path_guard::git_dir_is_local(folder) {
        return None;
    }
    // Git refuses Windows' verbatim `\\?\` paths.
    let output = crate::platform::program("git")
        .args(graphicle::path_guard::GIT_SAFE_ARGS)
        .arg("-C")
        .arg(crate::platform::simplified(folder.to_path_buf()))
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim_end_matches(['\n', '\r']);
    (output.status.success() && !text.is_empty() && !text.contains(['\n', '\0']))
        .then(|| text.to_string())
}

/// A path `git` printed, resolved against `folder` and made canonical.
/// A path on another machine (unless it is on the share `folder` is on), or
/// one a link leads there from, is left as it is: making it canonical would
/// connect there (GHSA-g6c9-j4vm-mwq4).
fn resolved(folder: &Path, printed: &str) -> PathBuf {
    let path = folder.join(printed);
    if leads_away(folder, &path) {
        return path;
    }
    path.canonical().unwrap_or(path)
}

/// Whether `path`, which git printed for `folder`, leads to another machine:
/// through a link, or by its spelling when it is not on the share `folder`
/// itself is on ([`graphicle::path_guard::leaves_share`]). A repository on a
/// share keeps its hooks there; a path to any other host or share is not
/// followed.
fn leads_away(folder: &Path, path: &Path) -> bool {
    use graphicle::path_guard::{leaves_share, link_points_remote, share_home};
    link_points_remote(path) || leaves_share(share_home(folder).as_deref(), path)
}

/// Whether `path` names its folder without `.`, `..` or a link at its last
/// part: canonical, or a missing last part under a canonical folder.
/// `Path::components` drops a trailing separator and a `.` part, while the
/// system follows a link before either (`lstat` of `.git/link/` or
/// `.git/link/.` looks where the link leads, and sees no link), so every
/// check runs on the path rebuilt from its parts.
fn plain_canonical(path: &Path) -> bool {
    let plain = path.components().all(|part| {
        !matches!(
            part,
            std::path::Component::CurDir | std::path::Component::ParentDir
        )
    });
    let clean: std::path::PathBuf = path.components().collect();
    plain
        && !clean.is_symlink()
        && (clean.canonical().is_ok_and(|real| real == clean)
            || clean
                .parent()
                .is_some_and(|parent| parent.canonical().is_ok_and(|real| real == parent)))
}

/// The top of the work tree that git printed (`printed`) for `folder`,
/// resolved; `None` when it leads to another machine than the share
/// `folder` is on ([`leads_away`]): git is then not run there, and the
/// paths git prints for it are not judged against that other share
/// (GHSA-g6c9-j4vm-mwq4).
fn top_level(folder: &Path, printed: &str) -> Option<PathBuf> {
    let root = resolved(folder, printed);
    (!leads_away(folder, &root)).then_some(root)
}

/// The repository containing `folder` (`None` outside one, or without
/// `git`), and the hooks folder setup may write: the one Git runs
/// (`git rev-parse --git-path hooks`, which follows `core.hooksPath`) when
/// it lies in the repository's Git folder.
pub fn repository(folder: &Path) -> Option<Repository> {
    let root = top_level(folder, &git(folder, &["rev-parse", "--show-toplevel"])?)?;
    let common = git(&root, &["rev-parse", "--git-common-dir"]).map(|dir| resolved(&root, &dir));
    let hooks = match git(&root, &["rev-parse", "--git-path", "hooks"]) {
        None => Err("git did not report the hooks folder".to_string()),
        Some(printed) => {
            let hooks = resolved(&root, &printed);
            // On another machine, unless on the share the repository
            // itself is on.
            let remote = leads_away(&root, &hooks);
            match &common {
                _ if remote => Err(format!(
                    "the hooks folder {} leads to another machine",
                    hooks.display()
                )),
                // A path that could not be made canonical (a link that
                // leads nowhere, or a missing folder with `..` in its path)
                // is compared as text, where `x/..` would pass for a folder
                // inside the Git folder: such a hooks folder is not used.
                _ if !plain_canonical(&hooks) => Err(format!(
                    "the hooks folder {} could not be resolved",
                    hooks.display()
                )),
                Some(common) if hooks.starts_with(common) => Ok(hooks),
                _ => Err(format!(
                    "core.hooksPath points to {}, outside this repository's Git folder",
                    hooks.display()
                )),
            }
        }
    };
    Some(Repository { root, hooks })
}

/// The block for `folder`: in a subshell, so that its variables and exits
/// stay its own. Its sync line reads `"$graphicle" … sync …`, so a reader
/// that looks for a `graphicle … sync` line finds it. It does nothing during a rebase, in another working tree of
/// the repository, or when no Graphicle program is found; it starts the
/// sync in the background with its output discarded, so Git never waits.
pub fn block(
    folder: &Path,
    root: &Path,
    program: &Path,
    data_dir: Option<&Path>,
) -> Result<String> {
    let text = |path: &Path| -> Result<String> {
        let text = path.to_string_lossy();
        if text.contains(['\n', '\r', '\0']) {
            return Err(Error::bad(format!(
                "A path with a line break cannot go into a Git hook: {}",
                path.display()
            )));
        }
        Ok(text.into_owned())
    };
    let folder_text = text(folder)?;
    // Git for Windows' sh reads `C:/...` paths, and its `pwd -P` prints
    // `/c/...`: there the root is written as Git prints it and compared with
    // `git rev-parse --show-toplevel` directly.
    #[cfg(windows)]
    let (shell, root_text, toplevel) = (
        |path: &Path| -> Result<String> { Ok(text(path)?.replace('\\', "/")) },
        match git(root, &["rev-parse", "--show-toplevel"]) {
            Some(printed) => printed,
            None => text(root)?.replace('\\', "/"),
        },
        "t=$(git rev-parse --show-toplevel 2>/dev/null) || exit 0",
    );
    #[cfg(not(windows))]
    let (shell, root_text, toplevel) = (
        text,
        text(root)?,
        "t=$(git rev-parse --show-toplevel 2>/dev/null) && t=$(cd \"$t\" && pwd -P) || exit 0",
    );
    let data = match data_dir {
        Some(directory) => format!(" --data-dir {}", quote(&shell(directory)?)),
        None => String::new(),
    };
    Ok(format!(
        "{START}{folder_text}
# Added by graphicle setup: refreshes Graphicle's copy of this folder in the background. graphicle disconnect removes it.
(
  d=$(git rev-parse --git-dir 2>/dev/null) || exit 0
  [ -d \"$d/rebase-merge\" ] || [ -d \"$d/rebase-apply\" ] && exit 0
  {toplevel}
  [ \"$t\" = {root} ] || exit 0
  graphicle={program}
  [ -x \"$graphicle\" ] || graphicle=$(command -v graphicle 2>/dev/null) || exit 0
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX
  \"$graphicle\"{data} sync {folder} --quiet </dev/null >/dev/null 2>&1 &
)
{END}",
        root = quote(&root_text),
        program = quote(&shell(program)?),
        folder = quote(&shell(folder)?),
    ))
}

/// The line to add by hand to a hooks folder setup does not write.
pub fn manual_line(folder: &Path, data_dir: Option<&Path>) -> String {
    let data = data_dir
        .map(|directory| format!(" --data-dir {}", quote(&directory.to_string_lossy())))
        .unwrap_or_default();
    format!(
        "graphicle{data} sync {} --quiet >/dev/null 2>&1 &",
        quote(&folder.to_string_lossy())
    )
}

/// The first and last lines of a marked block: the first is `start`
/// followed by the folder the block is for.
#[derive(Clone, Copy, Debug)]
pub struct Markers {
    pub start: &'static str,
    pub end: &'static str,
}

/// The freshness block's markers.
pub const SYNC: Markers = Markers {
    start: START,
    end: END,
};

/// The blocks of `text`: each one's lines `start..end` and folder.
fn blocks(lines: &[&str], markers: Markers) -> Vec<(usize, usize, PathBuf)> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(folder) = lines[i].trim_start().strip_prefix(markers.start)
            && let Some(end) = (i + 1..lines.len()).find(|j| lines[*j].trim() == markers.end)
        {
            found.push((i, end + 1, PathBuf::from(folder.trim_end_matches('\r'))));
            i = end + 1;
        } else {
            i += 1;
        }
    }
    found
}

/// The folders whose blocks `text` holds.
pub fn folders(text: &str) -> Vec<PathBuf> {
    blocks(&text.split('\n').collect::<Vec<_>>(), SYNC)
        .into_iter()
        .map(|(_, _, folder)| folder)
        .collect()
}

/// Whether a hook file is a shell script Graphicle may add lines to: no
/// `#!` line, or one naming a POSIX-style shell.
fn shell_script(text: &str) -> bool {
    let Some(first) = text.lines().next() else {
        return true;
    };
    let Some(command) = first.strip_prefix("#!") else {
        return true;
    };
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let mut name = Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name == "env" {
        name = words
            .find(|word| !word.starts_with('-'))
            .unwrap_or_default()
            .to_string();
    }
    matches!(
        name.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash"
    )
}

/// What [`upsert`] did to a hook.
#[derive(Debug, PartialEq)]
pub enum Upserted {
    /// The new text, and `added` or `updated`.
    Changed(String, &'static str),
    /// The block is there as it is.
    Unchanged,
    /// The hook is not a shell script; it was left alone.
    NotShell,
}

/// A hook's text with `block` (for `folder`): brought up to date where it
/// is; else before a final `exit` or `exec` line, which would end the hook
/// before it; else at the end. `None` is a hook that does not exist yet.
pub fn upsert(existing: Option<&str>, block: &str, folder: &Path) -> Upserted {
    upsert_marked(SYNC, existing, block, folder)
}

/// [`upsert`] for a block with other `markers`.
pub fn upsert_marked(
    markers: Markers,
    existing: Option<&str>,
    block: &str,
    folder: &Path,
) -> Upserted {
    let Some(text) = existing else {
        return Upserted::Changed(format!("#!/bin/sh\n{block}\n"), "added");
    };
    let mut lines: Vec<&str> = text.split('\n').collect();
    let new: Vec<&str> = block.split('\n').collect();
    if let Some((start, end, _)) = blocks(&lines, markers)
        .into_iter()
        .find(|(_, _, found)| found == folder)
    {
        if lines[start..end] == new[..] {
            return Upserted::Unchanged;
        }
        lines.splice(start..end, new);
        return Upserted::Changed(lines.join("\n"), "updated");
    }
    if !shell_script(text) {
        return Upserted::NotShell;
    }
    // The last line that runs something.
    let last = lines.iter().rposition(|line| {
        let line = line.trim();
        !line.is_empty() && !line.starts_with('#')
    });
    let ends_hook = last.is_some_and(|i| {
        let line = lines[i].trim();
        line == "exit" || line.starts_with("exit ") || line.starts_with("exec ")
    });
    if let (Some(at), true) = (last, ends_hook) {
        let mut insert = new.clone();
        insert.push("");
        lines.splice(at..at, insert);
        return Upserted::Changed(lines.join("\n"), "added");
    }
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str(block);
    out.push('\n');
    Upserted::Changed(out, "added")
}

/// `text` without the blocks for `folder` (every block when `None`), and
/// the blank line each one brought; `None` when there is none.
pub fn remove(text: &str, folder: Option<&Path>) -> Option<String> {
    remove_marked(SYNC, text, folder)
}

/// [`remove`] for blocks with other `markers`.
pub fn remove_marked(markers: Markers, text: &str, folder: Option<&Path>) -> Option<String> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let found: Vec<(usize, usize, PathBuf)> = blocks(&lines, markers)
        .into_iter()
        .filter(|(_, _, found)| folder.is_none_or(|folder| found == folder))
        .collect();
    if found.is_empty() {
        return None;
    }
    for (start, end, _) in found.into_iter().rev() {
        let (mut start, mut end) = (start, end);
        if start > 0
            && lines[start - 1].trim().is_empty()
            && (end >= lines.len() || lines[end].trim().is_empty())
        {
            start -= 1;
        } else if end < lines.len() && lines[end].trim().is_empty() && start > 0 {
            // A block put before a final `exit` brought the blank line
            // after it.
            end += 1;
        }
        lines.drain(start..end);
    }
    Some(lines.join("\n"))
}

/// Whether a hook holds nothing but its `#!` line.
pub fn empty(text: &str) -> bool {
    text.lines()
        .enumerate()
        .all(|(i, line)| line.trim().is_empty() || (i == 0 && line.starts_with("#!")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_blocks_use_the_root_git_prints() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonical().unwrap();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q"])
            .status();
        let block = block(
            &root,
            &root,
            Path::new(r"C:\Program Files\Graphicle\graphicle.exe"),
            Some(Path::new(r"D:\Profile\AppData\Local\Graphicle")),
        )
        .unwrap();
        assert!(
            block.contains("  t=$(git rev-parse --show-toplevel 2>/dev/null) || exit 0\n"),
            "{block}"
        );
        let compare = block
            .lines()
            .find(|line| line.contains("[ \"$t\" ="))
            .unwrap();
        assert!(
            !compare.contains('\\') && compare.contains(':'),
            "{compare}"
        );
        assert!(block.contains("graphicle='C:/Program Files/Graphicle/graphicle.exe'"));
        assert!(block.contains("--data-dir 'D:/Profile/AppData/Local/Graphicle' sync '"));
    }

    /// A hooks folder git names with `..` in it, or through a link that
    /// leads nowhere, could not be made canonical and is compared as text:
    /// it is not used.
    #[test]
    fn hooks_folders_with_dot_dot_or_a_dangling_link_are_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonical().unwrap();
        std::fs::create_dir_all(base.join("git/hooks")).unwrap();
        assert!(plain_canonical(&base.join("git/hooks")));
        assert!(plain_canonical(&base.join("git/missing")));
        assert!(!plain_canonical(&base.join("git/../elsewhere/hooks")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("nowhere"), base.join("git/dangling")).unwrap();
            assert!(!plain_canonical(&base.join("git/dangling")));
            // In a repository: git prints the configured path as it is.
            let repo = base.join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                std::process::Command::new("git")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .output()
                    .is_ok_and(|out| out.status.success())
            };
            if !git(&["init", "-q"]) {
                return;
            }
            assert!(git(&[
                "config",
                "core.hooksPath",
                ".git/hooks/../../../outside-missing"
            ]));
            let found = repository(&repo).unwrap();
            assert!(found.hooks.is_err(), "{:?}", found.hooks);
        }
    }

    /// 0.1.21 review (r2): a link that leads nowhere, named with a trailing
    /// separator or `/.` (where the system follows it before `lstat`
    /// looks), is still seen as a link, directly and as the hooks folder of
    /// a repository.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_with_a_trailing_separator_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonical().unwrap();
        std::fs::create_dir_all(base.join("git")).unwrap();
        std::os::unix::fs::symlink(base.join("nowhere"), base.join("git/dangling")).unwrap();
        for spelled in ["git/dangling/", "git/dangling/.", "git/dangling//"] {
            let path = PathBuf::from(format!("{}/{spelled}", base.display()));
            assert!(!plain_canonical(&path), "{spelled}");
        }
        assert!(plain_canonical(&PathBuf::from(format!(
            "{}/git/",
            base.display()
        ))));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .is_ok_and(|out| out.status.success())
        };
        if !git(&["init", "-q"]) {
            return;
        }
        std::os::unix::fs::symlink(base.join("nowhere"), repo.join(".git/dangling")).unwrap();
        for value in [".git/dangling/", ".git/dangling/."] {
            assert!(git(&["config", "core.hooksPath", value]));
            let found = repository(&repo).unwrap();
            assert!(found.hooks.is_err(), "{value}: {:?}", found.hooks);
        }
    }

    /// 0.1.21 (C9): a path git prints for a repository on a network share
    /// (its top, its hooks folder) is followed when it is on that same
    /// share; one on another host or share, or climbing out with `..`, is
    /// not, and from a local repository no network path is. On Unix `//x`
    /// is the local `/x`, so nothing here reaches a network.
    #[cfg(unix)]
    #[test]
    fn paths_git_prints_may_stay_on_the_repositorys_share() {
        let share = Path::new("//graphicle-test.invalid/share");
        // Looked at as a scan of that share looks, whatever other tests
        // scan meanwhile.
        let _scan = graphicle::extractors::markdown::enter_scan_root(Some(share));
        let repo = share.join("repo");
        assert!(!leads_away(&repo, &repo.join(".git/hooks")));
        assert!(!leads_away(&repo, &share.join("main/.git/hooks")));
        for away in [
            "//graphicle-test.invalid/other/hooks",
            "//elsewhere.invalid/share/hooks",
            "//graphicle-test.invalid/share/../other/hooks",
        ] {
            assert!(leads_away(&repo, Path::new(away)), "{away}");
        }
        let local = Path::new("/graphicle-test-local/repo");
        assert!(leads_away(local, &repo.join(".git/hooks")));
        assert!(!leads_away(local, &local.join(".git/hooks")));
    }

    /// 0.1.21 review (s2): a work-tree top that git prints on another
    /// machine than the folder's share (or, for a local folder, on any) is
    /// not taken: `repository` neither runs git there nor judges the hooks
    /// folder against that other share. On Unix `//x` is the local `/x`.
    #[cfg(unix)]
    #[test]
    fn a_top_level_on_another_machine_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonical().unwrap();
        let local = base.join("repo");
        std::fs::create_dir_all(&local).unwrap();
        for away in [
            "//elsewhere.invalid/share/wt",
            "//graphicle-test.invalid/other/wt",
        ] {
            assert_eq!(top_level(&local, away), None, "{away}");
        }
        assert_eq!(
            top_level(&local, &local.to_string_lossy()),
            Some(local.clone())
        );
        // A link in the folder to another machine.
        std::os::unix::fs::symlink(format!("/{}", base.display()), local.join("wt")).unwrap();
        assert_eq!(top_level(&local, "wt"), None);
        // From a repository on a share: the same share is kept, another is not.
        let share = Path::new("//graphicle-test.invalid/share");
        let _scan = graphicle::extractors::markdown::enter_scan_root(Some(share));
        let repo = share.join("repo");
        assert!(top_level(&repo, "//graphicle-test.invalid/share/repo").is_some());
        for away in [
            "//graphicle-test.invalid/other/repo",
            "//elsewhere.invalid/share/repo",
            "//graphicle-test.invalid/share/../other/repo",
        ] {
            assert_eq!(top_level(&repo, away), None, "{away}");
        }
    }

    fn sample() -> String {
        block(
            Path::new("/work/it's here/app"),
            Path::new("/work/it's here"),
            Path::new("/opt/homebrew/bin/graphicle"),
            Some(Path::new("/home/a/Library/Application Support/Graphicle")),
        )
        .unwrap()
    }

    #[test]
    fn the_block_quotes_every_path_and_never_blocks_git() {
        let block = sample();
        assert!(
            block.starts_with("# graphicle-sync-start /work/it's here/app\n"),
            "{block}"
        );
        assert!(block.ends_with(END));
        assert!(
            block.contains("[ \"$t\" = '/work/it'\\''s here' ] || exit 0"),
            "{block}"
        );
        assert!(
            block.contains(
                "\"$graphicle\" --data-dir '/home/a/Library/Application Support/Graphicle' sync '/work/it'\\''s here/app' --quiet </dev/null >/dev/null 2>&1 &"
            ),
            "{block}"
        );
        assert!(
            block
                .lines()
                .all(|line| !line.contains("graphicle-hook-start")),
            "never the engine's own marker"
        );
        assert!(super::block(Path::new("/a\nb"), Path::new("/a"), Path::new("/g"), None).is_err());
        assert_eq!(
            manual_line(Path::new("/w/app"), None),
            "graphicle sync '/w/app' --quiet >/dev/null 2>&1 &"
        );
    }

    #[test]
    fn hooks_keep_their_lines_and_get_the_block_once() {
        let folder = Path::new("/work/it's here/app");
        let block = sample();
        // A new hook.
        let Upserted::Changed(created, "added") = upsert(None, &block, folder) else {
            panic!()
        };
        assert!(created.starts_with("#!/bin/sh\n# graphicle-sync-start"));
        assert_eq!(upsert(Some(&created), &block, folder), Upserted::Unchanged);
        assert!(empty(&remove(&created, Some(folder)).unwrap()));
        // An existing hook keeps its lines; the block goes before its exit.
        let own = "#!/usr/bin/env bash\nset -e\nnpm run lint\nexit 0\n";
        let Upserted::Changed(text, "added") = upsert(Some(own), &block, folder) else {
            panic!()
        };
        assert!(
            text.starts_with("#!/usr/bin/env bash\nset -e\nnpm run lint\n# graphicle-sync-start")
        );
        assert!(text.ends_with(&format!("{END}\n\nexit 0\n")), "{text}");
        assert_eq!(folders(&text), vec![folder.to_path_buf()]);
        assert_eq!(remove(&text, Some(folder)).unwrap(), own);
        // A hook without an exit gets the block at its end.
        let plain = "#!/bin/sh\necho committed\n";
        let Upserted::Changed(text, _) = upsert(Some(plain), &block, folder) else {
            panic!()
        };
        assert!(text.starts_with(plain) && text.ends_with(&format!("{END}\n")));
        assert_eq!(remove(&text, None).unwrap(), plain);
        assert!(remove(plain, None).is_none());
        // Another folder's block stays when this folder's is removed.
        let other = block.replace("/work/it's here/app", "/work/it's here/api");
        let Upserted::Changed(both, _) =
            upsert(Some(&text), &other, Path::new("/work/it's here/api"))
        else {
            panic!()
        };
        let left = remove(&both, Some(folder)).unwrap();
        assert_eq!(folders(&left), vec![PathBuf::from("/work/it's here/api")]);
        // A hook in another language is left alone.
        assert_eq!(
            upsert(Some("#!/usr/bin/env python3\nprint(1)\n"), &block, folder),
            Upserted::NotShell
        );
    }

    #[test]
    fn upsert_keeps_one_block_for_a_folder_ending_in_a_space() {
        let folder = Path::new("/work/app ");
        let block = block(
            folder,
            Path::new("/work"),
            Path::new("/bin/graphicle"),
            None,
        )
        .unwrap();
        let Upserted::Changed(once, "added") = upsert(None, &block, folder) else {
            panic!()
        };
        assert_eq!(upsert(Some(&once), &block, folder), Upserted::Unchanged);
        assert_eq!(once.matches(START).count(), 1);
    }

    #[test]
    fn folders_preserve_a_trailing_space() {
        let folder = Path::new("/work/app ");
        let block = block(
            folder,
            Path::new("/work"),
            Path::new("/bin/graphicle"),
            None,
        )
        .unwrap();
        assert_eq!(folders(&block), vec![folder.to_path_buf()]);
    }

    #[test]
    fn remove_matches_a_folder_ending_in_a_space() {
        let folder = Path::new("/work/app ");
        let block = block(
            folder,
            Path::new("/work"),
            Path::new("/bin/graphicle"),
            None,
        )
        .unwrap();
        let hook = format!("#!/bin/sh\n{block}\n");
        assert_eq!(remove(&hook, Some(folder)).as_deref(), Some("#!/bin/sh"));
    }

    #[test]
    fn folders_that_differ_by_a_trailing_space_stay_distinct() {
        let app = Path::new("/work/app");
        let spaced = Path::new("/work/app ");
        let app_block = block(app, Path::new("/work"), Path::new("/bin/graphicle"), None).unwrap();
        let spaced_block = block(
            spaced,
            Path::new("/work"),
            Path::new("/bin/graphicle"),
            None,
        )
        .unwrap();
        let Upserted::Changed(one, "added") = upsert(None, &app_block, app) else {
            panic!()
        };
        let Upserted::Changed(both, "added") = upsert(Some(&one), &spaced_block, spaced) else {
            panic!()
        };
        assert_eq!(
            folders(&both),
            vec![app.to_path_buf(), spaced.to_path_buf()]
        );
        let left = remove(&both, Some(app)).unwrap();
        assert_eq!(folders(&left), vec![spaced.to_path_buf()]);
    }

    #[test]
    fn marked_blocks_preserve_a_folder_ending_in_a_space() {
        let markers = Markers {
            start: "# graphicle-wiki-start ",
            end: "# graphicle-wiki-end",
        };
        let folder = Path::new("/work/app ");
        let block = "# graphicle-wiki-start /work/app \necho wiki\n# graphicle-wiki-end";
        let Upserted::Changed(once, "added") = upsert_marked(markers, None, block, folder) else {
            panic!()
        };
        assert_eq!(
            upsert_marked(markers, Some(&once), block, folder),
            Upserted::Unchanged
        );
        assert_eq!(
            remove_marked(markers, &once, Some(folder)).as_deref(),
            Some("#!/bin/sh")
        );
    }

    #[test]
    fn crlf_marker_headers_strip_only_the_carriage_return() {
        let folder = Path::new("/work/app");
        let hook = "#!/bin/sh\r\n# graphicle-sync-start /work/app\r\necho sync\r\n# graphicle-sync-end\r\n";
        assert_eq!(folders(hook), vec![folder.to_path_buf()]);
        assert!(remove(hook, Some(folder)).is_some());
    }

    #[test]
    fn marker_headers_preserve_trailing_tabs_and_spaces_before_crlf() {
        let tabbed = "# graphicle-sync-start /work/tab\t\necho sync\n# graphicle-sync-end\n";
        let spaced_crlf =
            "# graphicle-sync-start /work/spaced \r\necho sync\r\n# graphicle-sync-end\r\n";
        assert_eq!(folders(tabbed), vec![PathBuf::from("/work/tab\t")]);
        assert_eq!(folders(spaced_crlf), vec![PathBuf::from("/work/spaced ")]);
    }
}
