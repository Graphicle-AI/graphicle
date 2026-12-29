// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/hooks.py
//! Native Git hook installation, detached rebuilds, and merge-driver setup.
pub use crate::hooks_runtime::{changed_files, dispatch, launch, run_worker, unquote_git_path};
use crate::{
    Result,
    git_run::{CheckedGit, GitUse},
    paths, process,
};
use serde_json::{Value, json};
use std::{
    fs::{self},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
pub const HOOK_MARKER: &str = "# graphicle-hook-start";
pub const HOOK_END: &str = "# graphicle-hook-end";
pub const CHECKOUT_MARKER: &str = "# graphicle-checkout-hook-start";
pub const CHECKOUT_END: &str = "# graphicle-checkout-hook-end";
pub const MERGE_HOOK_MARKER: &str = "# graphicle-merge-hook-start";
pub const MERGE_HOOK_END: &str = "# graphicle-merge-hook-end";
pub const REWRITE_HOOK_MARKER: &str = "# graphicle-rewrite-hook-start";
pub const REWRITE_HOOK_END: &str = "# graphicle-rewrite-hook-end";
/// The four hooks `hook install` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookKind {
    /// post-commit: rebuild the files the commit changed.
    Commit,
    /// post-checkout: an unscoped rebuild after a branch switch.
    Checkout,
    /// post-merge (0.9.89, #2418): an unscoped rebuild after a merge, so a
    /// symbol the graph.json merge driver's union resurrected is dropped.
    Merge,
    /// post-rewrite (Graphify 0.9.92, #4490): an unscoped rebuild when a
    /// rebase finishes, `git pull --rebase` included. post-commit skips every
    /// replayed commit (rebase-merge/ is on disk), and git runs post-rewrite
    /// once, after the last one, with the tree in its final state.
    Rewrite,
}
impl HookKind {
    pub fn name(self) -> &'static str {
        match self {
            HookKind::Commit => "post-commit",
            HookKind::Checkout => "post-checkout",
            HookKind::Merge => "post-merge",
            HookKind::Rewrite => "post-rewrite",
        }
    }
    fn markers(self) -> (&'static str, &'static str) {
        match self {
            HookKind::Commit => (HOOK_MARKER, HOOK_END),
            HookKind::Checkout => (CHECKOUT_MARKER, CHECKOUT_END),
            HookKind::Merge => (MERGE_HOOK_MARKER, MERGE_HOOK_END),
            HookKind::Rewrite => (REWRITE_HOOK_MARKER, REWRITE_HOOK_END),
        }
    }
}
const HOOK_KINDS: [HookKind; 4] = [
    HookKind::Commit,
    HookKind::Checkout,
    HookKind::Merge,
    HookKind::Rewrite,
];
/// `_load_graphifyrc`: `<root>/.graphiclerc`, parsed by [`crate::rcfile`]
/// (Graphify 0.9.87, #2961). Kept as the hooks-side name; returns
/// `viz_node_limit` (used here) beside any other option the file sets, and a
/// malformed line is an error naming it.
pub fn load_rc(root: &Path) -> Result<Value> {
    crate::rcfile::load_rc_file(root).map(|config| config.to_json())
}
pub fn git_root(path: &Path) -> Option<PathBuf> {
    // A path a link on the way leads to another machine from is not
    // resolved, and the `.git` of each folder above it would be looked up
    // through that link: no repository is found there (GHSA-g6c9-j4vm-mwq4).
    if crate::fsutil::link_points_remote(path) {
        return None;
    }
    // `symlink_metadata`, not `exists`: a `.git` link is not followed before
    // `git` checks where it leads (GHSA-g6c9-j4vm-mwq4).
    crate::extractors::resolution::resolved(path)
        .ancestors()
        .find(|p| p.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}
pub fn reject_windows_path(value: &str, source: &str) -> Result<()> {
    #[cfg(windows)]
    let _ = (value, source);
    #[cfg(not(windows))]
    if value.contains('\\')
        || regex::Regex::new(r"^[A-Za-z]:[\\/]")
            .unwrap()
            .is_match(value)
    {
        return Err(format!(
            "git hooks path from {source} looks like a Windows path: {}. On WSL/POSIX this can't resolve to a real directory. Unset it with `git config --local --unset core.hooksPath`, or set a POSIX path.",
            crate::python_compat::repr(&json!(value))
        ).into());
    }
    Ok(())
}
pub(crate) struct GitOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
pub(crate) fn git(root: &Path, args: &[&str]) -> Result<GitOutput> {
    git_for(root, GitUse::Query, args)
}
pub(crate) fn git_for(root: &Path, uses: GitUse, args: &[&str]) -> Result<GitOutput> {
    let git = CheckedGit::open(root, uses)?;
    let out = process::capture(
        git.command(Command::new("git")).args(args),
        Duration::from_secs(10),
    )
    .map_err(crate::Error::from)?;
    Ok(GitOutput {
        code: out.code.unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}
fn is_within(child: &Path, parent: &Path) -> bool {
    use crate::extractors::resolution::resolved;
    resolved(child).starts_with(resolved(parent))
}
/// One `git rev-parse` path flag, anchored on `root` and resolved.
fn rev_parse_path(root: &Path, flag: &str) -> Option<PathBuf> {
    let out = git(root, &["rev-parse", flag]).ok()?;
    let raw = out.stdout.trim();
    if out.code != 0 || raw.is_empty() || raw.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(crate::extractors::resolution::resolved(&root.join(raw)))
}
/// Git's own hooks directory, ignoring `core.hooksPath`; derived from the
/// common git dir so a linked worktree gets the main repo's `.git/hooks`.
fn builtin_hooks_dir(root: &Path) -> Option<PathBuf> {
    ["--git-common-dir", "--git-dir"]
        .iter()
        .find_map(|flag| rev_parse_path(root, flag))
        .map(|git_dir| crate::extractors::resolution::resolved(&git_dir.join("hooks")))
}
/// In-repo hook dirs (Husky) and git's own hooks dir only: a `core.hooksPath`
/// resolving anywhere else would make `hook install` write outside the repo.
fn hooks_path_allowed(root: &Path, candidate: &Path) -> bool {
    is_within(candidate, root)
        || builtin_hooks_dir(root)
            .is_some_and(|builtin| crate::extractors::resolution::resolved(candidate) == builtin)
}
pub fn hooks_dir(root: &Path) -> Result<PathBuf> {
    // Nothing under a `.git` that leads to another machine is touched, the
    // default hooks folder included (GHSA-g6c9-j4vm-mwq4).
    CheckedGit::open(root, GitUse::Query)?;
    // A repository on a network share the user chose keeps its hooks
    // there; a hooks folder on any other host or share is refused.
    let home = crate::fsutil::share_home(root);
    let home = home.as_deref();
    if let Ok(out) = git(root, &["rev-parse", "--git-path", "hooks"]) {
        let raw = out.stdout.trim();
        if out.code != 0 {
            let err = out.stderr.trim();
            let err = if err.is_empty() {
                format!("git exited with code {}", out.code)
            } else {
                err.to_string()
            };
            eprintln!(
                "[graphicle hooks] git could not resolve the hooks path for {}: {err}",
                root.display()
            );
        } else if !raw.is_empty() && !raw.contains(['\n', '\r', '\0']) {
            reject_windows_path(raw, "git rev-parse --git-path hooks")?;
            // The folder is resolved before anything looks at it, and one
            // that is on another machine, or that a link leads there from,
            // is refused (GHSA-g6c9-j4vm-mwq4). Everything below uses the
            // resolved path, so a `..` in git's answer is applied where
            // links lead, as it was checked.
            let path = hooks_folder_on(home, &root.join(raw));
            // Upstream treats an OSError while creating the directory like any
            // other git failure and falls back to `.git/hooks`.
            if let Ok(path) = path.as_ref()
                && hooks_path_allowed(root, path)
                && !crate::fsutil::is_link(path)
                && fs::create_dir_all(path).is_ok()
                && fs::symlink_metadata(path)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
            {
                return Ok(path.clone());
            } else {
                match &path {
                    Ok(path) => eprintln!(
                        "[graphicle hooks] refusing hooks path {}: it is outside {}. Installing into the default git hooks directory instead (#3869).",
                        path.display(),
                        crate::extractors::resolution::resolved(root).display()
                    ),
                    Err(e) => eprintln!(
                        "[graphicle hooks] refusing hooks path: {e}. Installing into the default git hooks directory instead."
                    ),
                }
                if let Some(default) = builtin_hooks_dir(root)
                    && let Ok(default) = hooks_folder_on(home, &default)
                    && !crate::fsutil::is_link(&default)
                    && fs::create_dir_all(&default).is_ok()
                    && fs::symlink_metadata(&default)
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
                {
                    return Ok(default);
                }
            }
        }
    }
    let path = hooks_folder_on(home, &root.join(".git/hooks"))?;
    if crate::fsutil::is_link(&path) {
        return Err(format!("git hooks directory {} is a symbolic link", path.display()).into());
    }
    fs::create_dir_all(&path).map_err(crate::Error::from)?;
    Ok(path)
}
/// [`hooks_folder_on`] for a repository on a local drive.
#[cfg(all(test, unix))]
fn local_hooks_folder(path: &Path) -> Result<PathBuf> {
    hooks_folder_on(None, path)
}
/// `path` resolved, or an error when it is on another machine than the
/// share `home` the repository itself is on ([`crate::fsutil::share_home`];
/// `None` for a local one), or a link on the way leads there
/// (GHSA-g6c9-j4vm-mwq4): a hooks folder is never created, listed or
/// written there. A repository the user chose on a share keeps its hooks
/// on that share.
fn hooks_folder_on(home: Option<&str>, path: &Path) -> Result<PathBuf> {
    if crate::fsutil::leaves_share(home, path) {
        return Err(format!(
            "git hooks are not used in {}: it is on another machine",
            path.display()
        )
        .into());
    }
    crate::fsutil::resolve_missing(path).map_err(|_| {
        format!(
            "git hooks are not used in {}: a link on the way leads to another machine or cannot be resolved",
            path.display()
        )
        .into()
    })
}
/// Whether the hook file `path` is a link (or lies behind one) to another
/// machine, or is spelled on another share than its folder: it is then
/// neither probed, read nor written. Only a plain file name is joined to a
/// hooks folder ([`hook_file`]), so the folder's share is the one
/// [`hooks_dir`] chose.
fn hook_points_remote(path: &Path) -> bool {
    let home = path.parent().and_then(crate::fsutil::share_home);
    crate::fsutil::leaves_share(home.as_deref(), path) || crate::fsutil::link_points_remote(path)
}
/// The hook file `name` in the hooks folder `dir`, or an error when `name`
/// is not one plain file name: an absolute name (`\\host\share\x`, `/x`),
/// a drive or `..` would replace or leave the folder, so the file could be
/// on another machine than the folder (GHSA-g6c9-j4vm-mwq4).
fn hook_file(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut parts = Path::new(name).components();
    let plain = matches!(parts.next(), Some(std::path::Component::Normal(_)))
        && parts.next().is_none()
        && !name.contains(['/', '\\']);
    if !plain {
        return Err(format!("{name:?} is not a hook file name").into());
    }
    Ok(dir.join(name))
}
pub fn user_hooks_dir(path: &Path) -> PathBuf {
    if path.file_name().and_then(|s| s.to_str()) == Some("_") {
        path.parent().unwrap_or(path).into()
    } else {
        path.into()
    }
}
fn read_hook(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(crate::Error::from)
}
fn write(path: &Path, s: &str) -> Result<()> {
    fs::write(path, s).map_err(crate::Error::from)
}
/// Write `s` to `path` as a regular file only: a symbolic link there (a
/// junction too) is refused, never followed (`O_NOFOLLOW` on Unix,
/// `FILE_FLAG_OPEN_REPARSE_POINT` on Windows).
fn write_regular(path: &Path, s: &str) -> Result<()> {
    crate::fsutil::write_no_follow(path, s.as_bytes()).map_err(crate::Error::from)
}
/// [`read_hook`] without following a symbolic link at the last part of
/// `path`: a link there (one made after the caller's check) is refused.
fn read_regular(path: &Path) -> Result<String> {
    crate::fsutil::read_text_no_follow(path)
        .map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(crate::Error::from)
}
/// Where the hook file `path` in the hooks folder `dir` really lies, when it
/// is a link that leads out of the repository (its working tree, or a bare
/// repository's own folder): such a file is the user's or another program's,
/// and is neither written nor removed (a deliberate difference: upstream
/// writes through it). A link to a script the repository keeps is followed.
fn hook_leaves_repository(dir: &Path, path: &Path) -> Option<PathBuf> {
    if !crate::fsutil::is_link(path) {
        return None;
    }
    let dir = crate::fsutil::resolve_missing(dir).ok()?;
    let own = dir
        .ancestors()
        .find_map(|folder| {
            if folder.file_name().is_some_and(|name| name == ".git") {
                folder.parent()
            } else {
                fs::symlink_metadata(folder.join(".git"))
                    .is_ok()
                    .then_some(folder)
            }
        })
        .or_else(|| {
            dir.parent()
                .filter(|p| p.join("HEAD").is_file() && p.join("objects").is_dir())
        })
        .unwrap_or(&dir);
    let real = crate::fsutil::resolve_missing(path).unwrap_or_else(|_| path.to_path_buf());
    (!real.starts_with(own) || real == path).then_some(real)
}
/// The line on a hook file [`hook_leaves_repository`] names.
fn left_alone(path: &Path, real: &Path) -> String {
    format!(
        "left alone: {} is a link that leads out of the repository (to {})",
        path.display(),
        crate::install_fs::printable(&real.to_string_lossy())
    )
}
pub fn install_hook(
    dir: &Path,
    name: &str,
    script: &str,
    marker: &str,
    end: &str,
) -> Result<String> {
    let path = hook_file(dir, name)?;
    if hook_points_remote(&path) {
        return Ok(format!(
            "left alone: {} leads to another machine",
            path.display()
        ));
    }
    if let Some(real) = hook_leaves_repository(dir, &path) {
        return Ok(left_alone(&path, &real));
    }
    let linked = crate::fsutil::is_link(&path);
    if fs::symlink_metadata(&path).is_ok() {
        let content = if linked {
            read_hook(&path)?
        } else {
            read_regular(&path)?
        };
        if content.contains(marker) {
            if !end.is_empty()
                && let (Some(a), Some(b)) = (content.find(marker), content.find(end))
                && b >= a
            {
                let updated = format!(
                    "{}{}{}",
                    &content[..a],
                    script.trim_end(),
                    &content[b + end.len()..]
                );
                if updated == content {
                    return Ok(format!("already installed at {}", path.display()));
                }
                if linked {
                    write(&path, &updated)?;
                } else {
                    write_regular(&path, &updated)?;
                }
                return Ok(format!(
                    "updated existing {name} hook at {}",
                    path.display()
                ));
            }
            return Ok(format!("already installed at {}", path.display()));
        }
        let appended = format!("{}\n\n{script}", content.trim_end());
        if linked {
            write(&path, &appended)?;
        } else {
            write_regular(&path, &appended)?;
        }
        return Ok(format!(
            "appended to existing {name} hook at {}",
            path.display()
        ));
    }
    write_regular(&path, &format!("#!/bin/sh\n{script}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = crate::fsutil::open_no_follow(&path).map_err(crate::Error::from)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(crate::Error::from)?;
    }
    Ok(format!("installed at {}", path.display()))
}
pub fn uninstall_hook(dir: &Path, name: &str, marker: &str, end: &str) -> Result<String> {
    let path = hook_file(dir, name)?;
    if hook_points_remote(&path) {
        return Ok(format!(
            "left alone: {} leads to another machine",
            path.display()
        ));
    }
    if let Some(real) = hook_leaves_repository(dir, &path) {
        return Ok(left_alone(&path, &real));
    }
    if fs::symlink_metadata(&path).is_err() {
        return Ok(format!("no {name} hook found - nothing to remove."));
    }
    let linked = crate::fsutil::is_link(&path);
    let content = if linked {
        read_hook(&path)?
    } else {
        read_regular(&path)?
    };
    if !content.contains(marker) {
        return Ok(format!(
            "graphicle hook not found in {name} - nothing to remove."
        ));
    }
    let re = regex::Regex::new(&format!(
        "(?s){}.*?{}\n?",
        regex::escape(marker),
        regex::escape(end)
    ))
    .map_err(crate::Error::from)?;
    let text = re.replace_all(&content, "").trim().to_string();
    if text.is_empty() || ["#!/bin/bash", "#!/bin/sh"].contains(&text.as_str()) {
        fs::remove_file(path.clone()).map_err(crate::Error::from)?;
        Ok(format!("removed {name} hook at {}", path.display()))
    } else {
        let rewritten = format!("{text}\n");
        if linked {
            write(&path, &rewritten)?;
        } else {
            write_regular(&path, &rewritten)?;
        }
        Ok(format!(
            "graphicle removed from {name} at {} (other hook content preserved)",
            path.display()
        ))
    }
}
pub fn rotating_prefix(path: &str) -> bool {
    regex::Regex::new(r"/snap/[^/]+/(\d+|current)/")
        .unwrap()
        .is_match(&path.replace('\\', "/"))
}
pub fn pinned_executable() -> String {
    std::env::current_exe()
        .ok()
        .filter(|p| !rotating_prefix(&p.to_string_lossy()))
        .filter(|p| !p.to_string_lossy().contains(['\n', '\r', '\0']))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}
pub fn merge_attr_line(out: &str) -> String {
    let out = if out.is_empty() || Path::new(out).is_absolute() || out.contains('\\') {
        paths::DEFAULT_OUT_DIR
    } else {
        out
    };
    format!("{}/graph.json merge=graphicle", out.trim_end_matches('/'))
}
pub fn has_merge_attr(content: &str) -> bool {
    content
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .any(|l| {
            let f = l.split_whitespace().collect::<Vec<_>>();
            f.first().is_some_and(|s| s.ends_with("graph.json"))
                && f[1..].contains(&"merge=graphicle")
        })
}
/// The command git starts to merge two graph.json files: `executable`, else
/// this program.
pub(crate) fn merge_driver(executable: Option<&str>) -> String {
    let pinned = executable
        .map(str::to_string)
        .unwrap_or_else(pinned_executable);
    format!(
        "{} merge-driver %O %A %B",
        if pinned.is_empty() {
            crate::cli::program().into()
        } else {
            shell_quote(&pinned)
        }
    )
}
pub fn register_merge_driver(root: &Path, executable: Option<&str>) -> Result<String> {
    let driver = merge_driver(executable);
    for (k, v) in [
        ("merge.graphicle.name", "graphicle graph.json union merge"),
        ("merge.graphicle.driver", driver.as_str()),
    ] {
        let result = git(root, &["config", k, v]);
        if !result.as_ref().is_ok_and(|r| r.code == 0) {
            return Ok(format!(
                "not registered (git config failed: {})",
                result.map(|r| r.stderr).unwrap_or_else(|e| e.to_string())
            ));
        }
    }
    let line = merge_attr_line(paths::OUT_DIR.as_str());
    let path = root.join(".gitattributes");
    // A linked .gitattributes is neither read nor written: git does not read
    // an in-tree .gitattributes that is a symbolic link (since 2.32), and an
    // append through it would land in whatever file it names (a repository
    // can commit such a link). A deliberate difference: upstream appends
    // through the link.
    if path.is_symlink() {
        return Ok(format!(
            "partially registered: .gitattributes is a symbolic link, left alone; add `{line}` to a regular .gitattributes by hand"
        ));
    }
    let mut content = if path.exists() {
        read_regular(&path)?
    } else {
        String::new()
    };
    if has_merge_attr(&content) {
        return Ok(format!("already registered ({line})"));
    }
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&line);
    content.push('\n');
    write_regular(&path, &content)?;
    Ok(format!("registered ({line})"))
}
pub fn unregister_merge_driver(root: &Path) -> Result<String> {
    for key in ["merge.graphicle.name", "merge.graphicle.driver"] {
        let _ = git(root, &["config", "--unset", key]);
    }
    let path = root.join(".gitattributes");
    // Install never writes into a linked .gitattributes; uninstall leaves one alone too.
    if path.is_symlink() {
        return Ok(".gitattributes is a symbolic link, left alone.".into());
    }
    if !path.exists() {
        return Ok("not registered - nothing to remove.".into());
    }
    let s = read_regular(&path)?;
    let kept = s
        .lines()
        .filter(|line| !has_merge_attr(line))
        .collect::<Vec<_>>();
    if kept.len() == s.lines().count() {
        return Ok("gitattributes entry not found - nothing to remove.".into());
    }
    if kept.is_empty() {
        fs::remove_file(path).map_err(crate::Error::from)?;
        Ok("removed (.gitattributes deleted - no other entries)".into())
    } else {
        write_regular(&path, &format!("{}\n", kept.join("\n")))?;
        Ok("removed from .gitattributes (other entries preserved)".into())
    }
}
pub fn merge_driver_status(root: &Path) -> String {
    let config = git(root, &["config", "--get", "merge.graphicle.driver"])
        .is_ok_and(|r| r.code == 0 && !r.stdout.trim().is_empty());
    // A linked .gitattributes is not read: git ignores it.
    let attributes = root.join(".gitattributes");
    let attr =
        !attributes.is_symlink() && read_regular(&attributes).is_ok_and(|s| has_merge_attr(&s));
    match (config, attr) {
        (true, true) => "registered",
        (true, false) => "partially registered (git config set, .gitattributes line missing)",
        (false, true) => "partially registered (.gitattributes line set, git config missing)",
        _ => "not registered",
    }
    .into()
}
pub fn script(checkout: bool, pinned: &str, viz: Option<i64>) -> String {
    let kind = if checkout {
        HookKind::Checkout
    } else {
        HookKind::Commit
    };
    script_for(kind, pinned, viz, crate::cli::program())
}
/// The hook block of `kind`.
pub fn hook_script(kind: HookKind, pinned: &str, viz: Option<i64>) -> String {
    script_for(kind, pinned, viz, crate::cli::program())
}
/// [`hook_script`] naming the executable `program`.
fn script_for(kind: HookKind, pinned: &str, viz: Option<i64>, program: &str) -> String {
    let (marker, end) = kind.markers();
    let export = viz
        .map(|n| {
            format!("export GRAPHICLE_VIZ_NODE_LIMIT=\"${{GRAPHICLE_VIZ_NODE_LIMIT:-{n}}}\"\n")
        })
        .unwrap_or_default();
    // A branch checkout, a completed merge and a finished rebase rebuild only
    // a graph that was built before; post-checkout also skips file checkouts
    // and a checkout that keeps HEAD (`git checkout -b`, Graphify #2421).
    // post-rewrite drains the old/new pairs git writes to its stdin, so git
    // never blocks on a full pipe, and skips an amend: post-commit rebuilt it.
    let event = match kind {
        HookKind::Commit => "",
        HookKind::Checkout => {
            "[ \"${3:-0}\" = \"1\" ] || exit 0\n[ \"${1:-}\" = \"${2:-}\" ] && exit 0\n[ -d \"${GRAPHICLE_OUT:-.graphicle}\" ] || exit 0\n"
        }
        HookKind::Merge => "[ -d \"${GRAPHICLE_OUT:-.graphicle}\" ] || exit 0\n",
        HookKind::Rewrite => {
            "[ -t 0 ] || cat >/dev/null\n[ \"${1:-}\" = \"rebase\" ] || exit 0\n[ -d \"${GRAPHICLE_OUT:-.graphicle}\" ] || exit 0\n"
        }
    };
    // Skip during a rebase, merge or cherry-pick to avoid blocking
    // `--continue` with unstaged changes. git keeps each signal on disk while
    // the hook that completes the operation runs, so that hook must not test
    // it (Graphify 0.9.92): post-merge runs beside MERGE_HEAD (#4463),
    // post-commit beside a pick's CHERRY_PICK_HEAD (#4490; the sequence rule
    // is in `hook launch`), and post-rewrite beside rebase-merge/.
    let skips: &[&str] = match kind {
        HookKind::Commit => &["-d rebase-merge", "-d rebase-apply", "-f MERGE_HEAD"],
        HookKind::Checkout => &[
            "-d rebase-merge",
            "-d rebase-apply",
            "-f MERGE_HEAD",
            "-f CHERRY_PICK_HEAD",
        ],
        HookKind::Merge => &["-d rebase-merge", "-d rebase-apply", "-f CHERRY_PICK_HEAD"],
        HookKind::Rewrite => &[],
    };
    let skips = skips
        .iter()
        .map(|test| {
            let (flag, name) = test.split_once(' ').unwrap();
            format!("[ {flag} \"$_GCL_GITDIR/{name}\" ] && exit 0\n")
        })
        .collect::<String>();
    let mode = kind.name();
    // The rebuild runs from the checkout's top level (Graphify 0.9.95, #3258):
    // with GIT_DIR exported and no GIT_WORK_TREE, git starts a hook in the
    // caller's directory, and `--show-toplevel` answers with that directory.
    // In the standard layout the top is the parent of the common .git dir;
    // GIT_WORK_TREE and --separate-git-dir layouts keep git's own answer.
    // GIT_DIR is rewritten to its absolute form so git still finds it.
    // `CDPATH=` keeps an exported CDPATH from making `cd` print the directory
    // into the captures (Graphify 0.9.103, #4977).
    format!(
        r#"{marker}
# Rebuild the knowledge graph using the {program} executable.
(
{export}{event}[ "${{GRAPHICLE_SKIP_HOOK:-0}}" = "1" ] && exit 0
_GCL_GITDIR=$(git rev-parse --git-dir 2>/dev/null) || exit 0
{skips}_GCL_GITDIR=$(CDPATH= cd "$_GCL_GITDIR" 2>/dev/null && pwd)
_GCL_COMMONDIR=$(CDPATH= cd "$(git rev-parse --git-common-dir 2>/dev/null)" 2>/dev/null && pwd)
[ -n "$_GCL_COMMONDIR" ] && [ "$_GCL_GITDIR" != "$_GCL_COMMONDIR" ] && exit 0
if [ -z "${{GIT_WORK_TREE:-}}" ] && [ "${{_GCL_COMMONDIR##*/}}" = ".git" ]; then
    _GCL_TOP=${{_GCL_COMMONDIR%/*}}
else
    _GCL_TOP=$(git rev-parse --show-toplevel 2>/dev/null)
fi
[ -n "$_GCL_TOP" ] && cd "$_GCL_TOP" || exit 0
[ -n "$_GCL_GITDIR" ] && GIT_DIR=$_GCL_GITDIR
_GCL_BIN={pinned}
if [ ! -x "$_GCL_BIN" ]; then
    _GCL_BIN=$(command -v {program} 2>/dev/null)
fi
if [ -z "$_GCL_BIN" ]; then
    echo "[graphicle hook] Executable not found; re-run {program} hook install." >&2
    exit 0
fi
"$_GCL_BIN" hook launch {mode}
)
{end}
"#,
        pinned = shell_quote(pinned)
    )
}
pub fn install(path: &Path) -> Result<String> {
    let root = git_root(path).ok_or_else(|| {
        format!(
            "No git repository found at or above {}",
            crate::extractors::resolution::resolved(path).display()
        )
    })?;
    let dir = user_hooks_dir(&hooks_dir(&root)?);
    let cfg = load_rc(&root)?;
    let pinned = pinned_executable();
    let viz = cfg["viz_node_limit"].as_i64();
    let mut output = String::new();
    for kind in HOOK_KINDS {
        let (marker, end) = kind.markers();
        let message = install_hook(
            &dir,
            kind.name(),
            &hook_script(kind, &pinned, viz),
            marker,
            end,
        )?;
        output.push_str(&format!("{}: {message}\n", kind.name()));
    }
    let merge = register_merge_driver(&root, Some(&pinned))?;
    Ok(format!("{output}merge driver: {merge}"))
}
pub fn uninstall(path: &Path) -> Result<String> {
    let root = git_root(path).ok_or_else(|| {
        format!(
            "No git repository found at or above {}",
            crate::extractors::resolution::resolved(path).display()
        )
    })?;
    let dir = user_hooks_dir(&hooks_dir(&root)?);
    let mut output = String::new();
    for kind in HOOK_KINDS {
        let (marker, end) = kind.markers();
        let message = uninstall_hook(&dir, kind.name(), marker, end)?;
        output.push_str(&format!("{}: {message}\n", kind.name()));
    }
    let merge = unregister_merge_driver(&root)?;
    Ok(format!("{output}merge driver: {merge}"))
}
/// `_comparable_block` (0.9.73, #3771): the graphicle block in `text` with its
/// per-install values blanked out, or `None` when the block has no end marker
/// (install cannot rewrite those either). The native block pins its executable
/// on the `_GCL_BIN=` line (shell-quoted, so any quoting form), where upstream
/// matches `_PINNED='…'`.
fn comparable_block(text: &str, marker: &str, end: &str) -> Option<String> {
    static PINNED: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)^_GCL_BIN=.*$").unwrap());
    static VIZ_EXPORT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^export GRAPHICLE_VIZ_NODE_LIMIT=.*\n").unwrap()
    });
    let start = text.find(marker)?;
    let stop = start + text[start..].find(end)?;
    let block = &text[start..stop + end.len()];
    let block = PINNED.replace_all(block, "_GCL_BIN=''");
    Some(VIZ_EXPORT.replace_all(&block, "").into_owned())
}
pub fn status(path: &Path) -> Result<String> {
    let Some(root) = git_root(path) else {
        return Ok("Not in a git repository.".into());
    };
    let dir = user_hooks_dir(&hooks_dir(&root)?);
    let cfg = load_rc(&root).unwrap_or(json!({}));
    let limit = cfg["viz_node_limit"].as_i64();
    let check = |kind: HookKind| {
        let (marker, end) = kind.markers();
        let p = dir.join(kind.name());
        if hook_points_remote(&p) {
            return "not installed (the hook leads to another machine, left alone)".into();
        }
        if !p.exists() {
            return "not installed".into();
        }
        let text = read_hook(&p).unwrap_or_default();
        if !text.contains(marker) {
            return "not installed (hook exists but graphicle not found)".into();
        }
        if let Some(limit) = limit {
            let re=regex::Regex::new(r#"export GRAPHICLE_VIZ_NODE_LIMIT="(?:\$\{GRAPHICLE_VIZ_NODE_LIMIT:-(\d+)\}|(\d+))""#).unwrap();
            let installed = re
                .captures(&text)
                .and_then(|c| c.get(1).or(c.get(2)))
                .and_then(|m| m.as_str().parse::<i64>().ok());
            if installed != Some(limit) {
                return format!(
                    "installed (out of date: hook has limit {}, .graphiclerc has {limit})",
                    installed.map(|n| n.to_string()).unwrap_or("unset".into())
                );
            }
        }
        // Upgrading does not touch hooks already on disk, so a block from an
        // older release keeps running its old script (#3771). The block names
        // the executable that installed it; one installed by another program
        // embedding this command line is current when nothing else differs.
        let installed = comparable_block(&text, marker, end);
        let current = comparable_block(
            &script_for(kind, "", None, crate::cli::PROGRAM),
            marker,
            end,
        );
        if let (Some(installed), Some(current)) = (&installed, &current)
            && !crate::cli::same_but_program(installed, current)
        {
            return format!(
                "installed (out of date: run `{} hook install` to refresh it)",
                crate::cli::program()
            );
        }
        "installed".into()
    };
    let mut output = String::new();
    for kind in HOOK_KINDS {
        output.push_str(&format!("{}: {}\n", kind.name(), check(kind)));
    }
    output.push_str(&format!("merge driver: {}", merge_driver_status(&root)));
    if let Some(limit) = limit {
        output.push_str(&format!("\nviz node limit: {limit}"));
    }
    Ok(output)
}
#[cfg(test)]
mod tests {
    use super::{install, status};
    use crate::cli::with_program;
    use std::{path::Path, process::Command};

    fn git_repo(root: &Path) {
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        // Pin the hooks dir locally so a global core.hooksPath never leaks in.
        let hooks = root.join(".git/hooks");
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    }

    /// A hook file that is a link to another machine is neither probed,
    /// read nor written, and a hooks folder git names through an in-tree
    /// link to another machine is not used. On Unix `//x` is the local path
    /// `/x`, so the targets exist, and only the check keeps them unchanged.
    #[cfg(unix)]
    #[test]
    fn hooks_linked_to_another_machine_are_left_alone() {
        use super::{hooks_dir, install_hook, local_hooks_folder, uninstall_hook};
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(tmp.path()).unwrap();
        let mine = "#!/bin/sh\necho mine\n";
        let target = base.join("target");
        std::fs::write(&target, mine).unwrap();
        let dir = base.join("hooks");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(format!("/{}", target.display()), dir.join("post-commit"))
            .unwrap();
        let (start, end) = ("# graphicle-hook-start", "# graphicle-hook-end");
        let message = install_hook(
            &dir,
            "post-commit",
            &format!("{start}\nx\n{end}\n"),
            start,
            end,
        )
        .unwrap();
        assert!(message.starts_with("left alone"), "{message}");
        let message = uninstall_hook(&dir, "post-commit", start, end).unwrap();
        assert!(message.starts_with("left alone"), "{message}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), mine);
        assert!(local_hooks_folder(Path::new("//graphicle-test.invalid/s/hooks")).is_err());
        // `core.hooksPath` naming an in-tree folder that links away.
        let away = base.join("away");
        std::fs::create_dir_all(&away).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_repo(&repo);
        std::os::unix::fs::symlink(format!("/{}", away.display()), repo.join(".husky")).unwrap();
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "core.hooksPath", ".husky"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(hooks_dir(&repo).is_err());
        assert!(status(&repo).is_err());
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
    }

    /// 0.1.21 review (r2): `status` leaves a hook in an in-tree hooks folder
    /// (`core.hooksPath = .husky`) that links to another machine alone; and
    /// a repository on a network share keeps a hooks folder on that share,
    /// not one on another. On Unix `//x` is the local path `/x`.
    #[cfg(unix)]
    #[test]
    fn status_leaves_a_linked_hook_alone_and_a_share_keeps_its_hooks() {
        use super::{hook_points_remote, hooks_folder_on};
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(tmp.path()).unwrap();
        let mine = "#!/bin/sh\necho mine\n";
        let target = base.join("target");
        std::fs::write(&target, mine).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".husky")).unwrap();
        git_repo(&repo);
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "core.hooksPath", ".husky"])
            .output()
            .unwrap();
        assert!(out.status.success());
        std::os::unix::fs::symlink(
            format!("/{}", target.display()),
            repo.join(".husky/post-commit"),
        )
        .unwrap();
        let report = status(&repo).unwrap();
        assert!(
            report.contains("post-commit: not installed (the hook leads to another machine"),
            "{report}"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), mine);
        // Looked at as a scan of that share looks, whatever other tests scan.
        let share = Path::new("//graphicle-test.invalid/s");
        let _scan = crate::extractors::markdown::enter_scan_root(Some(share));
        let home = Some("//graphicle-test.invalid/s");
        assert!(hooks_folder_on(home, &share.join("repo/.git/hooks")).is_ok());
        assert!(hooks_folder_on(home, Path::new("//graphicle-test.invalid/t/hooks")).is_err());
        assert!(hooks_folder_on(None, &share.join("repo/.git/hooks")).is_err());
        assert!(!hook_points_remote(
            &share.join("repo/.git/hooks/post-commit")
        ));
    }

    /// 0.1.21 review (s2): a hook name that is not one plain file name
    /// (absolute, on another share, or with `..`) is refused before anything
    /// is looked at, so a hook file is always in the hooks folder and on its
    /// share; and a path a link on the way leads to another machine from has
    /// no repository. On Unix `//x` is the local path `/x`.
    #[cfg(unix)]
    #[test]
    fn hook_files_stay_in_their_folder_and_links_away_have_no_repository() {
        use super::{git_root, hook_file, install_hook, uninstall_hook};
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(tmp.path()).unwrap();
        let dir = base.join("hooks");
        std::fs::create_dir_all(&dir).unwrap();
        let away = base.join("away");
        std::fs::create_dir_all(&away).unwrap();
        let (start, end) = ("# graphicle-hook-start", "# graphicle-hook-end");
        let script = format!("{start}\nx\n{end}\n");
        let remote = format!("/{}/post-commit", away.display());
        for name in [
            remote.as_str(),
            "//graphicle-test.invalid/t/post-commit",
            "../away/post-commit",
            "sub/post-commit",
            ".",
            "",
        ] {
            assert!(hook_file(&dir, name).is_err(), "{name}");
            assert!(
                install_hook(&dir, name, &script, start, end).is_err(),
                "{name}"
            );
            assert!(uninstall_hook(&dir, name, start, end).is_err(), "{name}");
        }
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
        assert_eq!(
            hook_file(&dir, "post-commit").unwrap(),
            dir.join("post-commit")
        );
        let message = install_hook(&dir, "post-commit", &script, start, end).unwrap();
        assert!(message.starts_with("installed"), "{message}");
        // A repository whose subfolder is a link to another machine: no
        // `.git` is looked up through that link, and none is found.
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_repo(&repo);
        std::os::unix::fs::symlink(format!("/{}", away.display()), repo.join("sub")).unwrap();
        assert_eq!(git_root(&repo.join("sub/file.rs")), None);
        assert_eq!(git_root(&repo.join("sub")), None);
        std::fs::create_dir_all(repo.join("plain")).unwrap();
        assert_eq!(git_root(&repo.join("plain/file.rs")), Some(repo.clone()));
    }

    /// Hook blocks name the executable that installed them. A block another
    /// program embedding this command line installed is current for this one,
    /// and the other way round; an edited block is still out of date.
    #[test]
    fn hooks_from_another_program_name_are_installed_not_out_of_date() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        git_repo(repo);
        with_program("embedding-cli", || install(repo)).unwrap();
        let hook = repo.join(".git/hooks/post-commit");
        let text = std::fs::read_to_string(&hook).unwrap();
        assert!(
            text.contains("command -v embedding-cli 2>/dev/null"),
            "{text}"
        );
        let current = "post-commit: installed\npost-checkout: installed\n";
        assert!(status(repo).unwrap().starts_with(current));
        install(repo).unwrap();
        let text = std::fs::read_to_string(&hook).unwrap();
        assert!(
            text.contains("command -v graphicle-graph 2>/dev/null"),
            "{text}"
        );
        let other = with_program("embedding-cli", || status(repo)).unwrap();
        assert!(other.starts_with(current), "{other}");
        std::fs::write(&hook, text.replace("hook launch", "hook-launch")).unwrap();
        let edited = with_program("embedding-cli", || status(repo)).unwrap();
        assert!(
            edited.starts_with(
                "post-commit: installed (out of date: run `embedding-cli hook install` to refresh it)\n"
            ),
            "{edited}"
        );
    }
}
