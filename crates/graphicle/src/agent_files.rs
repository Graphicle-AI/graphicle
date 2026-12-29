//! The files Graphicle changes outside its data folder for agents (`setup`,
//! `connect`). Every change is:
//! - marked, with comment markers or a named entry;
//! - preceded by a backup of the file as `<file>.graphicle-bak`, taken once:
//!   a later change keeps the first backup;
//! - idempotent: a run that would change nothing writes nothing;
//! - recorded in the data folder's `agent-changes.json`, so that `graphicle
//!   disconnect` and `graphicle uninstall` undo it ([`Change`]).
//!
//! Undoing a change puts the backup back, bytes and permission bits, when
//! the file is then the same as its backup; otherwise only Graphicle's part
//! is removed and the backup is kept.
//!
//! A backup inside a Git working tree is kept out of Git: the repository's
//! `.git/info/exclude` gets a marked `*.graphicle-bak` line (recorded, and
//! removed by `graphicle disconnect` once no backup is left), so a copy of
//! an ignored file such as `.claude/settings.local.json` never shows in
//! `git status`. A `.claude/settings.local.json` that setup creates, whose
//! hooks name the program and the data folder, gets its own line in the
//! same block. Folder syncs never read backups either
//! ([`crate::local::folder_walk`]).
use crate::platform::CanonicalExt;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What a backup's name adds to the file's.
pub const BACKUP_SUFFIX: &str = ".graphicle-bak";
/// The record of changes, in the data folder.
const RECORD: &str = "agent-changes.json";

/// `<file>.graphicle-bak`, beside `path`.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

/// Whether `path`, which a file Graphicle did not write names (an agent
/// entry's `--data-dir`, a tool call's file), must not be looked at from the
/// local side of `folder`: on another machine than the share `folder` itself
/// is on, or behind a link that leads there (GHSA-g6c9-j4vm-mwq4). A
/// repository can ship such a file, so the path is compared as text only.
/// Both readings of a `..` in it are checked: where the links on the way
/// lead, and on the absolute text, where Windows applies `..` before it
/// follows any link (`local_link\..\away`).
pub(crate) fn named_away(folder: &Path, path: &Path) -> bool {
    use graphicle::path_guard::{leaves_share, link_points_remote, share_home};
    let home = share_home(folder);
    let leads_away = |form: &Path| leaves_share(home.as_deref(), form) || link_points_remote(form);
    if leads_away(path) {
        return true;
    }
    // JSON text is Unicode, so every named path is.
    let Some(text) = as_text(path).to_str().map(graphicle::paths::normpath) else {
        return true;
    };
    let lexical = PathBuf::from(text);
    lexical != path && leads_away(&lexical)
}

/// `path` made absolute as text, no file looked at.
fn as_text(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Why Graphicle leaves `path`, one of its files in the project folder
/// `folder` (`.mcp.json`, `.claude/settings.local.json`,
/// `.vscode/mcp.json`), alone, or `None`: a link on the way, the client's
/// folder itself for one, leads out of the project's repository, into a
/// `.git` folder or to another computer. A repository can ship such a link,
/// so it is asked before anything looks at the file.
pub(crate) fn led_out(folder: &Path, path: &Path) -> Option<String> {
    graphicle::path_guard::project_file(folder, path, graphicle::path_guard::Reach::Repository)
        .err()
}

/// Where `path`, one of its files in the project folder `folder`, really
/// lies: inside the project's repository, by the rule of [`led_out`] (a
/// package of a monorepo may link its `.claude` to the top one). A file
/// that is itself a link is refused unless `follow_leaf_symlink`.
pub(crate) fn project_file(
    folder: &Path,
    path: &Path,
    follow_leaf_symlink: bool,
) -> Result<PathBuf> {
    if !follow_leaf_symlink && path.is_symlink() {
        return Err(Error::bad(format!(
            "Refusing to access symlink {}",
            path.display()
        )));
    }
    graphicle::path_guard::project_file(folder, path, graphicle::path_guard::Reach::Repository)
        .map_err(Error::bad)
}

/// The text of `path`, a file a repository can ship; `None` when it cannot
/// be read, is no UTF-8 text, or lies behind a link to another computer,
/// which is not followed.
pub(crate) fn shipped_text(path: &Path) -> Option<String> {
    let bytes = graphicle::path_guard::read_local(path).ok()?;
    String::from_utf8(bytes).ok()
}

/// Read at most `max` bytes from `path` without following a leaf symlink or
/// blocking on a special file (FIFO/device/socket). Rejects files larger than
/// `max` bytes and rejects non-regular files.
pub(crate) fn read_no_follow_bounded(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to read symlink",
        ));
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds {max} bytes"),
        ));
    }
    Ok(bytes)
}

/// UTF-8 variant of [`read_no_follow_bounded`].
pub(crate) fn read_no_follow_string_bounded(path: &Path, max: usize) -> std::io::Result<String> {
    let bytes = read_no_follow_bounded(path, max)?;
    String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text"))
}

/// Ensure `path` resolves inside `root` without following any escaping or
/// dangling symlink. When `follow_leaf_symlink` is `false`, a leaf symlink is
/// refused even when its target stays inside `root`.
pub(crate) fn ensure_within_root(
    root: &Path,
    path: &Path,
    follow_leaf_symlink: bool,
) -> Result<PathBuf> {
    let root_canon = root
        .canonical()
        .map_err(|_| Error::bad(format!("Root folder is unavailable: {}", root.display())))?;
    if !follow_leaf_symlink
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(Error::bad(format!(
            "Refusing to access symlink {}",
            path.display()
        )));
    }
    let parent_traversal = match path.strip_prefix(root) {
        Ok(rel) => rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        Err(_) => path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
    };
    if parent_traversal {
        if let Ok(canon) = path.canonical()
            && canon.starts_with(&root_canon)
        {
            return Ok(canon);
        }
        return Err(Error::bad(format!(
            "Path traversal not permitted: {}",
            path.display()
        )));
    }
    let abs = std::path::absolute(path)?;
    let mut cursor = abs.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(cursor) {
            if meta.file_type().is_symlink() && !follow_leaf_symlink && tail.is_empty() {
                return Err(Error::bad(format!(
                    "Refusing symlink path {}",
                    path.display()
                )));
            }
            let canon = cursor.canonical().map_err(|_| {
                Error::bad(format!(
                    "Path contains a broken or unreadable link: {}",
                    path.display()
                ))
            })?;
            if !canon.starts_with(&root_canon) {
                return Err(Error::bad(format!(
                    "Path {} resolves outside {}",
                    path.display(),
                    root.display()
                )));
            }
            let mut out = canon;
            for part in tail.iter().rev() {
                if part == std::ffi::OsStr::new("..") {
                    return Err(Error::bad(format!(
                        "Path traversal not permitted: {}",
                        path.display()
                    )));
                }
                if part != std::ffi::OsStr::new(".") {
                    out.push(part);
                }
            }
            return Ok(out);
        }
        let Some(name) = cursor.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        cursor = parent;
    }
    Err(Error::bad(format!(
        "Path {} is outside {}",
        path.display(),
        root.display()
    )))
}

/// Back up `path` before Graphicle changes it: copy it, with its permission
/// bits, to [`backup_path`] unless a backup is there already (the first one
/// is kept). Returns the backup when there is one; a file that does not
/// exist, or is not a regular file, has none.
pub fn backup_once(path: &Path) -> Result<Option<PathBuf>> {
    let backup = backup_path(path);
    if std::fs::symlink_metadata(&backup).is_ok() {
        return Ok(Some(backup));
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let bytes = read_no_follow_bounded(path, 16 * 1024 * 1024)?;
    write_backup(&backup, mode_of(&meta), |file| file.write_all(&bytes))?;
    Ok(Some(backup))
}

/// Publish a complete backup atomically. A stopped or failed write leaves
/// only a temporary file, never the final name that makes `backup_once`
/// believe the original has already been saved.
fn write_backup(
    backup: &Path,
    mode: u32,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let parent = backup
        .parent()
        .ok_or_else(|| Error::bad("Backup has no parent directory"))?;
    // Named with the backup suffix: a copy left by a stopped process stays
    // under the protections every backup has (the repository's exclude
    // block, the folder sync's skip list, `graphicle disconnect`'s list).
    let temporary = parent.join(format!(".graphicle-backup-{}{BACKUP_SUFFIX}", crate::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let published = (|| -> Result<()> {
        let mut file = options.open(&temporary)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        set_mode(&temporary, mode)?;
        match std::fs::hard_link(&temporary, backup) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            // A filesystem without hard links (FAT, exFAT, some network
            // shares): publish by rename, atomic too. Only another Graphicle
            // could create the name in between, with the same original.
            Err(_) if !backup.exists() => Ok(std::fs::rename(&temporary, backup)?),
            Err(error) => Err(error.into()),
        }
    })();
    let removed = match std::fs::remove_file(&temporary) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    if let Err(error) = published {
        let _ = removed;
        return Err(error);
    }
    removed?;
    Ok(())
}

/// [`backup_once`], and when the backup is new and lies in a Git working
/// tree, the repository's `.git/info/exclude` keeps it out of Git
/// ([`exclude_backups`]); the change is recorded in the data folder `data`.
pub fn backup_in(data: &Path, path: &Path) -> Result<Option<PathBuf>> {
    let existed = std::fs::symlink_metadata(backup_path(path)).is_ok();
    let backup = backup_once(path)?;
    if !existed && let Some(backup) = &backup {
        exclude_backups(data, backup)?;
    }
    Ok(backup)
}

/// The first line of the block Graphicle adds to `.git/info/exclude`.
pub const EXCLUDE_START: &str =
    "# graphicle-backups-start (added by graphicle setup; graphicle disconnect removes it)";
/// The block's last line.
pub const EXCLUDE_END: &str = "# graphicle-backups-end";
/// The pattern the block holds.
const EXCLUDE_PATTERN: &str = "*.graphicle-bak";

/// The working tree's top level and the exclude file of the Git repository
/// whose working tree holds `folder`; `None` outside one (and inside a Git
/// folder itself), where git is not started ([`crate::git_run`]), and when
/// either leads to another machine. Git is run only when a `.git` lies at or
/// above `folder`.
pub(crate) fn work_tree(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    use crate::git_hooks::{git, leads_away, top_level};
    // `symlink_metadata`: a `.git` that is a link is not followed here.
    folder
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())?;
    if git(folder, &["rev-parse", "--is-inside-work-tree"])? != "true" {
        return None;
    }
    let printed = git(folder, &["rev-parse", "--show-toplevel"])?;
    let root = top_level(folder, &printed)?;
    let common = git(&root, &["rev-parse", "--git-common-dir"])?;
    let common_dir = root.join(common);
    let exclude = root.join(git(&root, &["rev-parse", "--git-path", "info/exclude"])?);
    if leads_away(&root, &exclude) {
        return None;
    }
    let exclude = ensure_within_root(&common_dir, &exclude, false).ok()?;
    Some((root, exclude))
}

/// The lines `start..end` of the backups block in an exclude file's lines.
fn exclude_block(lines: &[&str]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|line| line.trim() == EXCLUDE_START)?;
    let end = (start + 1..lines.len()).find(|i| lines[*i].trim() == EXCLUDE_END)?;
    Some((start, end + 1))
}

/// Keep `backup` out of Git when it lies in a working tree: a marked
/// `*.graphicle-bak` block in the repository's exclude file (backed up
/// first, recorded in `data`), unless the file has that pattern already.
pub fn exclude_backups(data: &Path, backup: &Path) -> Result<()> {
    exclude_in_block(data, backup, EXCLUDE_PATTERN)
}

/// Keep a file Graphicle created in a working tree out of Git, such as
/// Claude Code's personal `.claude/settings.local.json`, whose hooks name the
/// program and the data folder by absolute path: its path from the working
/// tree's top level joins the marked block, which `graphicle disconnect`
/// removes.
pub fn exclude_created(data: &Path, file: &Path) -> Result<()> {
    let Some((root, _)) = file.parent().and_then(work_tree) else {
        return Ok(());
    };
    let file = std::path::absolute(file)?;
    let file = match (file.parent(), file.file_name()) {
        (Some(parent), Some(name)) => parent.canonical()?.join(name),
        _ => return Ok(()),
    };
    let Ok(relative) = file.strip_prefix(&root) else {
        return Ok(());
    };
    let pattern = format!("/{}", relative.to_string_lossy().replace('\\', "/"));
    exclude_in_block(data, &file, &pattern)
}

/// Why a write failed when the file system refused it (a read-only folder,
/// Claude Code's or Codex's sandbox): `not writable: <the OS error>`; `None`
/// for any other error.
pub fn write_failure(error: &Error) -> Option<String> {
    error
        .message
        .strip_prefix("Local I/O failed: ")
        .map(|os| format!("not writable: {os}"))
}

/// `error`, from a write of `path`, naming the file when the file system
/// refused the write: `<path>: not writable: <the OS error>`.
pub fn naming(path: &Path, error: Error) -> Error {
    match write_failure(&error) {
        Some(reason) => Error::bad(format!("{}: {reason}", path.display())),
        None => error,
    }
}

/// A line Graphicle could not add to a repository's exclude file.
#[derive(Clone, Debug, PartialEq)]
pub struct Unexcluded {
    /// The exclude file.
    pub file: PathBuf,
    /// The line it lacks: `*.graphicle-bak`, or a created file's path.
    pub pattern: String,
    /// Why: `not writable: <the OS error>`.
    pub reason: String,
}

thread_local! {
    /// The lines this thread could not add to exclude files, until
    /// [`take_unexcluded`] takes them.
    static UNEXCLUDED: std::cell::RefCell<Vec<Unexcluded>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The lines this thread could not add to an exclude file since the last
/// call, each once: setup's summary gives them to add by hand.
pub fn take_unexcluded() -> Vec<Unexcluded> {
    UNEXCLUDED.with(|list| std::mem::take(&mut *list.borrow_mut()))
}

/// Add `pattern` to the marked block of the exclude file of the working tree
/// that holds `file` (the block is created, after a backup of the file, when
/// it is missing; nothing is added when the file has the pattern outside the
/// block), and record the change in `data`. An exclude file that cannot be
/// written (a read-only `.git`, as in Codex's sandbox) is left as it is:
/// the line only keeps a file out of `git status`, so the change it goes
/// with is still made, and [`take_unexcluded`] has the line.
fn exclude_in_block(data: &Path, file: &Path, pattern: &str) -> Result<()> {
    let Some(folder) = file.parent() else {
        return Ok(());
    };
    let Some((root, exclude)) = work_tree(folder) else {
        return Ok(());
    };
    if exclude.is_symlink() {
        return Ok(());
    }
    let existed = std::fs::symlink_metadata(&exclude).is_ok();
    let text = match read_no_follow_string_bounded(&exclude, 1024 * 1024) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Ok(()),
    };
    let mut lines: Vec<&str> = text.split('\n').collect();
    let written = match exclude_block(&lines) {
        Some((start, end)) => {
            if lines[start..end].iter().any(|line| line.trim() == pattern) {
                Ok(())
            } else {
                lines.insert(end - 1, pattern);
                write(&exclude, lines.join("\n").as_bytes(), 0o644)
            }
        }
        None if lines.iter().any(|line| line.trim() == pattern) => return Ok(()),
        None => {
            let mut updated = text.clone();
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(&format!("{EXCLUDE_START}\n{pattern}\n{EXCLUDE_END}\n"));
            backup_once(&exclude).and_then(|_| write(&exclude, updated.as_bytes(), 0o644))
        }
    };
    if let Err(error) = written {
        let Some(reason) = write_failure(&error) else {
            return Err(error);
        };
        let line = Unexcluded {
            file: exclude,
            pattern: pattern.to_string(),
            reason,
        };
        UNEXCLUDED.with(|list| {
            let mut list = list.borrow_mut();
            if !list
                .iter()
                .any(|known| known.file == line.file && known.pattern == line.pattern)
            {
                list.push(line);
            }
        });
        return Ok(());
    }
    record(
        data,
        Change {
            path: std::path::absolute(&exclude)?,
            kind: "exclude".into(),
            folder: Some(root),
            created: !existed,
            ..Change::default()
        },
    )
}

/// `text` (an exclude file) without the backups block; `None` when it has
/// none.
pub fn remove_exclude(text: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let (start, end) = exclude_block(&lines)?;
    lines.drain(start..end);
    Some(lines.join("\n"))
}

/// The `*.graphicle-bak` files under `root` (Git's folder, dependency and
/// build folders skipped), at most `limit` entries looked at. None when a
/// link on the way to `root` now leads to another computer.
pub fn backups_under(root: &Path, limit: usize) -> Vec<PathBuf> {
    if graphicle::path_guard::chosen_folder_leads_away(root) {
        return Vec::new();
    }
    let mut walk = ignore::WalkBuilder::new(root);
    walk.hidden(false)
        .follow_links(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false);
    walk.filter_entry(|entry| {
        entry.depth() == 0
            || !crate::local::SKIPPED_NAMES.contains(&entry.file_name().to_string_lossy().as_ref())
    });
    walk.build()
        .take(limit)
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(BACKUP_SUFFIX))
        .map(|entry| entry.into_path())
        .collect()
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}
#[cfg(not(unix))]
fn mode_of(_: &std::fs::Metadata) -> u32 {
    0o644
}
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}

/// Replace `path` with `bytes` through a temporary file in its folder, with
/// the permission bits `mode`. A symlink is never replaced.
fn replace(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if path.is_symlink() {
        return Err(Error::bad(format!(
            "Refusing to replace the symlink {}",
            path.display()
        )));
    }
    let parent = path
        .parent()
        .ok_or_else(|| Error::bad("File has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".graphicle-{}", crate::id()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| -> Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        set_mode(&temporary, mode)?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Write `bytes` to `path`, keeping the permission bits of the file it
/// replaces (`mode` for a new file).
pub fn write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mode = std::fs::symlink_metadata(path)
        .map(|meta| mode_of(&meta))
        .unwrap_or(mode);
    replace(path, bytes, mode)
}

/// Write a client's JSON file after a change that leaves `document`: the
/// in-place edit `edited` of the file's text `original` when it reads as
/// `document` (every other byte kept: indentation, compact arrays,
/// comments, the final newline), else `document` in the file's style
/// ([`crate::json_edit::render`]). A file with comments is never rewritten
/// whole: that is an error. The file keeps its permission bits (a new one
/// is private).
pub fn write_json(
    path: &Path,
    original: Option<&str>,
    edited: Option<String>,
    document: &Value,
) -> Result<()> {
    let text = match edited {
        Some(text) if crate::json_edit::parse(&text).as_ref() == Some(document) => text,
        _ => {
            if original.is_some_and(crate::json_edit::has_comments) {
                return Err(Error::bad(format!(
                    "{} has comments that a rewrite would drop, so Graphicle left it alone",
                    path.display()
                )));
            }
            crate::json_edit::render(document, original)
        }
    };
    write(path, text.as_bytes(), 0o600)
}

/// Put `backup` back as `path`, its bytes and permission bits, and remove it.
pub fn restore(path: &Path, backup: &Path) -> Result<()> {
    let bytes = std::fs::read(backup)?;
    let mode = mode_of(&std::fs::metadata(backup)?);
    replace(path, &bytes, mode)?;
    std::fs::remove_file(backup)?;
    Ok(())
}

/// One change Graphicle made outside its data folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The file changed, absolute.
    pub path: PathBuf,
    /// What the change is:
    /// - `mcp`: an entry in a JSON MCP configuration (`group` holds it);
    /// - `codex`: a `[mcp_servers.<entry>]` table of Codex's `config.toml`;
    /// - `hooks`: session-capture hooks in a JSON hooks file;
    /// - `instructions`: the marked Graphicle section of AGENTS.md or
    ///   CLAUDE.md;
    /// - `git-hook`: the marked block of a Git hook that keeps `folder`
    ///   fresh;
    /// - `removed-mcp`, `removed-codex`: a Graphify entry a switch removed,
    ///   put back on disconnect (`replaced` holds it);
    /// - `exclude`: the `*.graphicle-bak` block of a repository's
    ///   `.git/info/exclude` (`folder` is the working tree);
    /// - `muse-plugin`: Graphicle's Muse Code plugin (`path` is its manifest
    ///   in the data folder), installed for every project.
    pub kind: String,
    /// The agent client, for entries and capture hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The project folder the change belongs to, when it belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// The project an entry names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The entry's name (`mcp`, `codex`, and the `removed-*` kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// The JSON object holding the entry (`mcpServers`, `servers`, or
    /// OpenCode's `mcp` or `mcp.servers`, the `servers` object inside `mcp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Graphicle created the file.
    #[serde(default)]
    pub created: bool,
    /// What the change replaced, put back when it is undone: Graphify's
    /// section (`{"text": …}`), entry (`{"value": …}`) or Codex table
    /// (`{"text": …}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Value>,
}

impl Change {
    /// The fields that identify a change: one record per file, kind, entry
    /// and folder.
    fn key(&self) -> (&Path, &str, Option<&str>, Option<&Path>) {
        (
            &self.path,
            &self.kind,
            self.entry.as_deref(),
            self.folder.as_deref(),
        )
    }
}

/// The record of changes in a data folder.
#[derive(Default, Serialize, Deserialize)]
pub struct Changes {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub changes: Vec<Change>,
}

/// The changes recorded in the data folder `directory`: none when there is
/// no record; an error when the record cannot be read, so that nothing
/// overwrites it (it holds which files Graphicle created).
pub fn load(directory: &Path) -> Result<Changes> {
    let path = directory.join(RECORD);
    let unreadable = || {
        Error::bad(format!(
            "The record of the files Graphicle changed, {}, cannot be read; fix it or move it away, then run the command again",
            path.display()
        ))
    };
    if path.is_symlink() {
        return Err(unreadable());
    }
    match read_no_follow_bounded(&path, 4 * 1024 * 1024) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Changes::default()),
        Err(_) => Err(unreadable()),
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| unreadable()),
    }
}

/// [`load`] for reading only: none when the record is missing or cannot be
/// read.
pub fn recorded(directory: &Path) -> Vec<Change> {
    load(directory)
        .map(|changes| changes.changes)
        .unwrap_or_default()
}

/// The record's lock (`agent-changes.lock` in the data folder), held until
/// the returned file is dropped: two processes never change the record at
/// once.
fn lock(directory: &Path) -> Result<std::fs::File> {
    let path = directory.join("agent-changes.lock");
    if path.is_symlink() {
        return Err(Error::bad("The record's lock file cannot be a symlink"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    file.lock()?;
    Ok(file)
}

/// Change the record of the data folder `directory` under its lock: `change`
/// gets the record as it is now and edits it; the result is saved.
pub fn update<T>(directory: &Path, change: impl FnOnce(&mut Changes) -> T) -> Result<T> {
    let _lock = lock(directory)?;
    let mut changes = load(directory)?;
    let result = change(&mut changes);
    save(directory, &changes)?;
    Ok(result)
}

/// Save `changes` in the data folder `directory`; an empty record removes
/// the file.
fn save(directory: &Path, changes: &Changes) -> Result<()> {
    let path = directory.join(RECORD);
    if changes.changes.is_empty() {
        if std::fs::symlink_metadata(&path).is_ok() {
            std::fs::remove_file(&path)?;
        }
        return Ok(());
    }
    let record = Changes {
        version: 1,
        changes: changes.changes.clone(),
    };
    crate::local::write_private(&path, &serde_json::to_vec_pretty(&record)?)
}

/// Record `change` in the data folder `directory`, unless the same change
/// (file, kind, entry and folder) is recorded: the first record keeps what
/// was there before Graphicle (`created`, `replaced`).
pub fn record(directory: &Path, change: Change) -> Result<()> {
    if load(directory)?.changes.iter().any(|existing| {
        existing.key() == change.key() && (existing.replaced.is_some() || change.replaced.is_none())
    }) {
        return Ok(());
    }
    update(directory, |changes| {
        match changes
            .changes
            .iter_mut()
            .find(|existing| existing.key() == change.key())
        {
            // A later change may name what it replaced when the first did not.
            Some(existing) => {
                if existing.replaced.is_none() && change.replaced.is_some() {
                    existing.replaced = change.replaced;
                }
            }
            None => changes.changes.push(change),
        }
    })
}

/// Whether `entry`, a client's MCP server entry, runs a Graphicle program's
/// MCP server: its command is a program named `graphicle…` and its
/// arguments include `mcp`.
pub fn is_graphicle_entry(entry: &Value) -> bool {
    let (command, args) = command_line(entry);
    let name = Path::new(command)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.starts_with("graphicle") && args.contains(&"mcp")
}

/// The program and the arguments of an MCP entry, as text: its `command`
/// and `args`, or OpenCode's one `command` list (the program first).
pub fn command_line(entry: &Value) -> (&str, Vec<&str>) {
    fn text(values: &[Value]) -> Vec<&str> {
        values.iter().filter_map(Value::as_str).collect()
    }
    match &entry["command"] {
        Value::Array(words) => (
            words.first().and_then(Value::as_str).unwrap_or_default(),
            words.get(1..).map(text).unwrap_or_default(),
        ),
        command => (
            command.as_str().unwrap_or_default(),
            entry["args"]
                .as_array()
                .map(Vec::as_slice)
                .map(text)
                .unwrap_or_default(),
        ),
    }
}

/// The arguments of an MCP entry, as text.
pub fn arguments(entry: &Value) -> Vec<&str> {
    command_line(entry).1
}

/// The data folder a `graphicle` command line opens: its `--data-dir`, else
/// the platform's default folder, made canonical when it exists. The line
/// can come from a file that a repository ships: a folder on another
/// computer than `data`, this store's canonical folder, is given as it is
/// spelled, never looked at ([`named_away`]).
pub fn store_of<'a>(args: impl IntoIterator<Item = &'a str>, data: &Path) -> PathBuf {
    match named_store(args) {
        Some(named) if named_away(data, &named) => named,
        Some(named) => named.canonical().unwrap_or(named),
        None => {
            let default = crate::local::default_data_dir();
            default.canonical().unwrap_or(default)
        }
    }
}

/// The `--data-dir` of a `graphicle` command line, as it is spelled.
fn named_store<'a>(args: impl IntoIterator<Item = &'a str>) -> Option<PathBuf> {
    let mut args = args.into_iter();
    args.find(|arg| *arg == "--data-dir")?;
    args.next().map(PathBuf::from)
}

/// Whether `data` (a data folder) is the store a `graphicle` command line
/// with `args` opens. One on another computer than `data` ([`named_away`])
/// is not, whatever it holds.
pub fn same_store<'a>(args: impl IntoIterator<Item = &'a str>, data: &Path) -> bool {
    let data = data.canonical().unwrap_or_else(|_| data.to_path_buf());
    let args: Vec<&str> = args.into_iter().collect();
    // Asked first: on macOS and Linux the paths `//x` and `/x` are equal.
    !named_store(args.iter().copied()).is_some_and(|named| named_away(&data, &named))
        && store_of(args, &data) == data
}

/// Whether an MCP entry serves the data folder `data`.
pub fn entry_uses_store(entry: &Value, data: &Path) -> bool {
    same_store(arguments(entry), data)
}

/// The project an MCP entry's `--project` names: `None` for an entry that
/// follows the folder its client starts it in (`.` or VS Code's
/// `${workspaceFolder}`) or names none.
pub fn entry_project(entry: &Value) -> Option<String> {
    let args = arguments(entry);
    let named = args
        .iter()
        .position(|arg| *arg == "--project")
        .and_then(|at| args.get(at + 1))?;
    (!matches!(*named, "." | "${workspaceFolder}")).then(|| named.to_string())
}

/// Whether a Graphicle MCP entry belongs to `project` of the store `data`:
/// it opens that store, and names that project or follows its folder.
pub fn entry_serves(entry: &Value, data: &Path, project: Option<&str>) -> bool {
    is_graphicle_entry(entry)
        && entry_uses_store(entry, data)
        && project.is_none_or(|project| entry_project(entry).is_none_or(|named| named == project))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A `.claude/settings.local.json` that setup created holds absolute
    /// paths: its line joins the marked block once, beside the backups'
    /// pattern, and goes with the block.
    #[test]
    fn a_created_settings_file_is_kept_out_of_git_with_the_block() {
        // Its git children must not copy a lock file that a
        // flock-sensitive test has open (see fork_guard.rs).
        #[cfg(unix)]
        let _forking = crate::fork_guard::forking();
        let dir = tempfile::tempdir().unwrap();
        let initialized = std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(dir.path())
            .status()
            .is_ok_and(|status| status.success());
        if !initialized {
            return; // no Git here
        }
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let settings = dir.path().join(".claude/settings.local.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, b"{}\n").unwrap();
        exclude_created(&data, &settings).unwrap();
        exclude_created(&data, &settings).unwrap();
        let backup = dir.path().join("a.json.graphicle-bak");
        std::fs::write(&backup, b"{}\n").unwrap();
        exclude_backups(&data, &backup).unwrap();
        let exclude = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude.matches("\n/.claude/settings.local.json\n").count(),
            1,
            "{exclude}"
        );
        assert!(exclude.contains("\n*.graphicle-bak\n"), "{exclude}");
        let removed = remove_exclude(&exclude).unwrap();
        assert!(!removed.contains("settings.local.json"), "{removed}");
        assert!(!removed.contains(EXCLUDE_START), "{removed}");
    }

    #[test]
    fn the_first_backup_is_kept_and_restored_with_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        assert_eq!(backup_once(&file).unwrap(), None, "nothing to back up");
        std::fs::write(&file, b"{\"a\":1}\n").unwrap();
        set_mode(&file, 0o640).unwrap();
        let backup = backup_once(&file).unwrap().unwrap();
        assert_eq!(backup, dir.path().join("settings.json.graphicle-bak"));
        write(&file, b"{\"a\":2}\n", 0o600).unwrap();
        assert_eq!(backup_once(&file).unwrap(), Some(backup.clone()));
        assert_eq!(std::fs::read(&backup).unwrap(), b"{\"a\":1}\n");
        #[cfg(unix)]
        assert_eq!(
            mode_of(&std::fs::metadata(&file).unwrap()),
            0o640,
            "a write keeps the file's mode"
        );
        set_mode(&file, 0o600).unwrap();
        restore(&file, &backup).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"a\":1}\n");
        #[cfg(unix)]
        assert_eq!(mode_of(&std::fs::metadata(&file).unwrap()), 0o640);
        assert!(!backup.exists());
    }

    #[test]
    fn an_interrupted_backup_write_does_not_publish_a_partial_backup() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("settings.json.graphicle-bak");
        let result = write_backup(&backup, 0o600, |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "simulated interrupted write",
            ))
        });

        assert!(result.is_err());
        assert!(!backup.exists(), "an incomplete copy is not a backup");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn a_change_is_recorded_once_and_an_empty_record_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let change = Change {
            path: dir.path().join(".mcp.json"),
            kind: "mcp".into(),
            client: Some("claude-code".into()),
            entry: Some("graphicle".into()),
            group: Some("mcpServers".into()),
            created: true,
            ..Change::default()
        };
        record(dir.path(), change.clone()).unwrap();
        record(
            dir.path(),
            Change {
                created: false,
                ..change.clone()
            },
        )
        .unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.changes, vec![change]);
        update(dir.path(), |changes| changes.changes.clear()).unwrap();
        assert!(!dir.path().join(RECORD).exists());
        // A record that cannot be read is never overwritten.
        std::fs::write(dir.path().join(RECORD), b"{not json").unwrap();
        let refused = record(
            dir.path(),
            Change {
                path: dir.path().join("AGENTS.md"),
                kind: "instructions".into(),
                ..Change::default()
            },
        )
        .unwrap_err();
        assert!(
            refused.message.contains("cannot be read"),
            "{}",
            refused.message
        );
        assert_eq!(
            std::fs::read(dir.path().join(RECORD)).unwrap(),
            b"{not json"
        );
        assert!(recorded(dir.path()).is_empty());
    }

    #[test]
    fn entries_belong_to_their_store_and_project() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonical().unwrap();
        let named = |store: &Path, project: &str| json!({"command":"/bin/graphicle","args":["--data-dir",store,"mcp","--project",project]});
        let entry = named(&data, "p1");
        assert!(entry_uses_store(&entry, &data));
        assert!(entry_serves(&entry, &data, Some("p1")));
        assert!(!entry_serves(&entry, &data, Some("p2")));
        assert!(entry_serves(&entry, &data, None));
        assert!(!entry_serves(
            &named(Path::new("/elsewhere"), "p1"),
            &data,
            Some("p1")
        ));
        let follows =
            json!({"command":"graphicle","args":["--data-dir",data,"mcp","--project","."]});
        assert_eq!(entry_project(&follows), None);
        assert!(entry_serves(&follows, &data, Some("p1")));
        assert_eq!(entry_project(&entry).as_deref(), Some("p1"));
    }

    /// On macOS and Linux `//x` is `/x`, so an existing folder spelled as
    /// Windows spells another computer shows whether it was looked at: it
    /// would have come back in its canonical form.
    #[test]
    fn a_data_folder_on_another_computer_is_never_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonical().unwrap();
        let away = format!("/{}", data.display());
        let spelled = [away.as_str(), r"\\files.invalid\s\x", "//files.invalid/s/x"];
        for named in spelled {
            let args = ["--data-dir", named, "mcp"];
            assert_eq!(store_of(args, &data), PathBuf::from(named), "{named}");
            assert!(!same_store(args, &data), "{named}");
        }
        #[cfg(unix)]
        {
            let link = data.join("link");
            std::os::unix::fs::symlink(&away, &link).unwrap();
            let args = ["--data-dir", link.to_str().unwrap()];
            assert_eq!(store_of(args, &data), link);
        }
        let own = data.to_str().unwrap();
        assert!(same_store(["--data-dir", own], &data));
    }

    #[test]
    fn graphicle_entries_run_a_graphicle_programs_mcp_server() {
        assert!(is_graphicle_entry(
            &json!({"command":"/opt/homebrew/bin/graphicle","args":["mcp","--project","."]})
        ));
        assert!(is_graphicle_entry(
            &json!({"command":"/usr/local/bin/graphicle-0.1.0","args":["--data-dir","/d","mcp"]})
        ));
        assert!(!is_graphicle_entry(
            &json!({"command":"graphicle","args":["conflicting"]})
        ));
        assert!(!is_graphicle_entry(
            &json!({"command":"npx","args":["graphicle-mcp","mcp"]})
        ));
    }
}
