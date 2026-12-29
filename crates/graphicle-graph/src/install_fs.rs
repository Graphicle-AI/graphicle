// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/install.py
//! Installer file operations preserve unrelated configuration and user text.
use crate::{Result, fsutil, paths};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
/// How far a link in a project may lead for a file the installer reads,
/// writes or removes there ([`project_file`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The project folder.
    Project,
    /// The Git repository that holds the project folder: a package of a
    /// monorepo may link its AGENTS.md to the top one.
    Repository,
    /// Any folder of this computer: an uninstall takes Graphicle's own
    /// section out of the file a user's link names (#3805).
    Computer,
}
/// Where `path`, a file or folder of the project folder `project`, really
/// lies, or the reason the installer leaves it alone: a link on the way
/// (a repository can commit one at any name, a folder's too) leads out of
/// `reach`, into a `.git` folder, or to another computer. Such a link is
/// refused before anything looks at what it names (GHSA-g6c9-j4vm-mwq4).
/// The project folder itself is the user's choice, link or not. Nothing
/// need exist at `path`.
pub fn project_file(
    project: &Path,
    path: &Path,
    reach: Reach,
) -> std::result::Result<PathBuf, String> {
    let root = fs::canonicalize(project)
        .map(|root| fsutil::plain_root(&root))
        // A folder that is not there yet: the links above it are resolved as
        // they are for the file below (macOS keeps `/var` behind one).
        .or_else(|_| fsutil::resolve_missing(project))
        .unwrap_or_else(|_| crate::detect_ignore::absolute_lexical(project));
    let named = match path.strip_prefix(project) {
        Ok(relative) => root.join(relative),
        Err(_) => path.to_path_buf(),
    };
    let shown = printable(&path.to_string_lossy());
    let real = fsutil::resolve_missing(&named).map_err(|error| {
        if fsutil::is_refusal(&error) {
            format!("{shown} leads to another computer through a link, so it is left alone")
        } else {
            format!("{shown} cannot be resolved ({error}), so it is left alone")
        }
    })?;
    let within = |top: &Path| {
        real.strip_prefix(top).is_ok_and(|rest| {
            !rest
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        })
    };
    if reach == Reach::Computer
        || within(&root)
        || (reach == Reach::Repository && repository(&root).is_some_and(|top| within(&top)))
    {
        return Ok(real);
    }
    Err(format!(
        "{shown} leads out of the project through a link (to {}), so it is left alone",
        printable(&real.to_string_lossy())
    ))
}
/// The nearest folder from `root` up with a `.git`, unless it holds the
/// user's home folder: with a home kept in Git, every folder below it
/// would otherwise be one project.
fn repository(root: &Path) -> Option<PathBuf> {
    let top = root
        .ancestors()
        .find(|folder| fs::symlink_metadata(folder.join(".git")).is_ok())?;
    let home = std::env::home_dir().and_then(|home| fs::canonicalize(home).ok());
    let holds_home = home.is_some_and(|home| fsutil::plain_root(&home).starts_with(top));
    (!holds_home).then(|| top.to_path_buf())
}
/// `text` for a terminal: a control character (a link's target can hold
/// one) as `?`.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}
/// Whether `path` is a file, asked without following a link to another
/// computer.
pub fn is_file(path: &Path) -> bool {
    !fsutil::link_points_remote(path) && path.is_file()
}
pub fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(crate::Error::from)
}
/// Write an installer file (agent settings, hooks, instructions). A link at
/// `path` is followed, so a file the user keeps in a dotfiles folder stays
/// linked; files in the output or cache folder use
/// [`paths::write_output_text`] instead, which never writes through a link.
pub fn write(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(crate::Error::from)?;
    }
    paths::write_text_atomic(path, content).map_err(crate::Error::from)
}
/// `_read_keep_newline` (#4360): the file's text with bare `\n` line endings,
/// so the section helpers work on it unchanged, and the file's own dominant
/// ending (`\r\n` when it has any, else `\n`) for the write to restore.
pub fn read_keep_newline(path: &Path) -> Result<(String, &'static str)> {
    let raw = fs::read_to_string(path).map_err(crate::Error::from)?;
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    Ok((raw.replace("\r\n", "\n").replace('\r', "\n"), newline))
}
/// `_write_keep_newline` (#4360): write bare-`\n` text with `newline` endings.
/// A file with no convention of its own (a fresh install) is written LF.
pub fn write_keep_newline(path: &Path, text: &str, newline: &str) -> Result<()> {
    if newline == "\n" {
        write(path, text)
    } else {
        write(path, &text.replace('\n', newline))
    }
}
pub fn remove(path: &Path) -> Result<bool> {
    // A link to another computer goes without a look at what it names.
    if fsutil::is_link(path) && fsutil::link_points_remote(path) {
        fs::remove_file(path)
            .or_else(|_| fs::remove_dir(path))
            .map_err(crate::Error::from)?;
        return Ok(true);
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() {
        // Windows removes a link to a folder as a folder.
        fs::remove_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e))
    } else if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .map_err(crate::Error::from)?;
    Ok(true)
}
pub fn replace_section(content: &str, marker: &str, new_section: &str) -> String {
    replace_section_with_boundary(content, marker, new_section, "## ")
}
pub fn replace_section_with_boundary(
    content: &str,
    marker: &str,
    new_section: &str,
    boundary: &str,
) -> String {
    let lines = content.split('\n').collect::<Vec<_>>();
    let Some(start) = lines.iter().rposition(|l| l.trim() == marker) else {
        return if content.trim().is_empty() {
            new_section.trim_start().into()
        } else {
            format!("{}\n\n{}", content.trim_end(), new_section.trim_start())
        };
    };
    let end = (start + 1..lines.len())
        .find(|i| lines[*i].starts_with(boundary))
        .unwrap_or(lines.len());
    let head = lines[..start].join("\n");
    let tail = lines[end..].join("\n");
    let mut parts = vec![];
    if !head.trim_end().is_empty() {
        parts.push(head.trim_end());
    }
    parts.push(new_section.trim());
    if !tail.trim_start().is_empty() {
        parts.push(tail.trim_start());
    }
    let mut out = parts.join("\n\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
pub fn remove_section(content: &str, marker: &str, boundary: &str) -> Option<String> {
    let mut content = content.to_string();
    let mut removed = false;
    loop {
        let lines = content.split('\n').collect::<Vec<_>>();
        let Some(start) = lines.iter().rposition(|s| s.trim() == marker) else {
            break;
        };
        let end = (start + 1..lines.len())
            .find(|i| lines[*i].starts_with(boundary))
            .unwrap_or(lines.len());
        let head = lines[..start].join("\n");
        let tail = lines[end..].join("\n");
        let head = head.trim_end();
        let tail = tail.trim_start();
        content = if !head.is_empty() && !tail.is_empty() {
            format!("{head}\n\n{tail}")
        } else {
            format!("{head}{tail}")
        };
        removed = true;
    }
    removed.then(|| content.trim_end().into())
}
pub fn strip_section(path: &Path, marker: &str, boundary: &str) -> Result<bool> {
    let Ok((s, newline)) = read_keep_newline(path) else {
        return Ok(false);
    };
    let Some(cleaned) = remove_section(&s, marker, boundary) else {
        return Ok(false);
    };
    // A symlinked file (e.g. CLAUDE.md -> AGENTS.md) is emptied through the
    // link rather than unlinked, so the link survives uninstall (0.9.73, #3805).
    if cleaned.is_empty() && !path.is_symlink() {
        remove(path)?;
    } else {
        // The file keeps its own line endings (#4360).
        write_keep_newline(path, &format!("{cleaned}\n"), newline)?;
    }
    Ok(true)
}
/// `_is_graphify_skill_registration`: a `# graphicle` section is the
/// registration the engine writes when it carries the bullet naming the
/// skill and its trigger, which a hand-written section has no reason to
/// repeat (Graphify 0.9.101).
fn is_engine_registration(section: &[&str]) -> bool {
    section.iter().any(|line| {
        line.trim().starts_with("- **graphicle** (`") && line.contains("Trigger: `/graphicle`")
    })
}
/// `_remove_skill_registration(..., only_graphify_written=True)` (Graphify
/// 0.9.101): remove the global skill registration from the user's
/// CLAUDE.md or CODEBUDDY.md, which every global uninstall visits, also for
/// users who never installed the skill there. Only `# graphicle` sections the
/// engine wrote go; a hand-written one stays, and a file holding both is
/// left as is. The section is bounded by the next H1, line endings and a BOM
/// are kept, a symlinked file is edited in place, and the file is deleted
/// only when nothing else was in it. A file without the heading is never
/// decoded. Returns the lines to print (`prefix` leads the first).
pub fn remove_global_registration(target: &Path, prefix: &str) -> Vec<String> {
    const MARKER: &str = "# graphicle";
    let Ok(bytes) = fs::read(target) else {
        return vec![];
    };
    if !bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()) {
        return vec![];
    }
    let (content, newline) = match read_keep_newline(target) {
        Ok(read) => read,
        Err(e) => return vec![format!("{prefix}skipped: {e}")],
    };
    let bom = if content.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let content = &content[bom.len()..];
    let lines: Vec<&str> = content.split('\n').collect();
    let written: Vec<bool> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim() == MARKER)
        .map(|(start, _)| {
            let end = (start + 1..lines.len())
                .find(|&j| lines[j].starts_with("# "))
                .unwrap_or(lines.len());
            is_engine_registration(&lines[start + 1..end])
        })
        .collect();
    if !written.iter().any(|&w| w) {
        return vec![];
    }
    if !written.iter().all(|&w| w) {
        return vec![
            format!(
                "{prefix}left as is: {} also has a `{MARKER}` section the engine did not write",
                target.display()
            ),
            format!(
                "  hint: remove the engine's own `{MARKER}` block (the one naming the graphicle skill) by hand"
            ),
        ];
    }
    let Some(cleaned) = remove_section(content, MARKER, "# ") else {
        return vec![];
    };
    let result = if cleaned.is_empty() && bom.is_empty() && !target.is_symlink() {
        remove(target).map(|_| ())
    } else {
        write_keep_newline(target, &format!("{bom}{cleaned}\n"), newline)
    };
    match result {
        Ok(()) => vec![format!("{prefix}skill registration removed")],
        Err(e) => vec![format!("{prefix}skipped: {e}")],
    }
}
pub fn register_block(path: &Path, block: &str) -> Result<bool> {
    let (old, newline) = if path.exists() {
        read_keep_newline(path)?
    } else {
        (String::new(), "\n")
    };
    let text = replace_section_with_boundary(&old, "# graphicle", block, "# ");
    if old == text {
        return Ok(false);
    }
    write_keep_newline(path, &text, newline)?;
    Ok(true)
}
pub fn update_section(path: &Path, section: &str) -> Result<bool> {
    let (old, newline) = if path.exists() {
        read_keep_newline(path)?
    } else {
        (String::new(), "\n")
    };
    let text = if path.exists() {
        replace_section(&old, "## graphicle", section)
    } else {
        section.into()
    };
    if old == text {
        return Ok(false);
    }
    write_keep_newline(path, &text, newline)?;
    Ok(true)
}
pub fn strip_json_comments(raw: &str) -> String {
    let chars = raw.chars().collect::<Vec<_>>();
    let (mut i, mut string, mut escaped, mut line, mut block) = (0, false, false, false, false);
    let mut result = String::new();
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied().unwrap_or('\0');
        if line {
            if ch == '\n' {
                line = false;
                result.push(ch);
            }
            i += 1;
            continue;
        }
        if block {
            if ch == '*' && next == '/' {
                block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if string {
            result.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                string = false;
            }
            i += 1;
            continue;
        }
        if ch == '/' && next == '/' {
            line = true;
            i += 2;
            continue;
        }
        if ch == '/' && next == '*' {
            block = true;
            i += 2;
            continue;
        }
        result.push(ch);
        if ch == '"' {
            string = true;
        }
        i += 1;
    }
    regex::Regex::new(r",(\s*[}\]])")
        .unwrap()
        .replace_all(&result, "$1")
        .into_owned()
}
pub fn json_like(path: &Path) -> Value {
    if !path.exists() {
        return json!({});
    }
    let Ok(mut raw) = read(path) else {
        return json!({});
    };
    if path.extension().is_some_and(|s| s == "jsonc") {
        raw = strip_json_comments(&raw);
    }
    serde_json::from_str::<Value>(&raw)
        .ok()
        .filter(Value::is_object)
        .unwrap_or(json!({}))
}
/// `_read_json_like_for_merge` (Graphify 0.9.112, #5265): [`json_like`] for
/// a config that will be rewritten. A missing file is `{}`; an existing one
/// that does not parse as a JSON object is refused instead of being replaced
/// by a file holding only Graphicle's entry. A UTF-8 BOM is tolerated.
pub fn json_like_for_merge(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let mut raw = read(path).map_err(|_| refuse(path))?;
    raw = raw.trim_start_matches('\u{feff}').to_string();
    if path.extension().is_some_and(|s| s == "jsonc") {
        raw = strip_json_comments(&raw);
    }
    serde_json::from_str::<Value>(&raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| refuse(path).into())
}
pub fn refuse(path: &Path) -> String {
    format!(
        "[graphicle] refusing to modify {}: not valid JSON (fix or move it and re-run)",
        path.display()
    )
}
pub fn settings(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    Ok(read(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
        .filter(Value::is_object)
        .ok_or_else(|| refuse(path))?)
}
pub fn json_text(v: &Value) -> String {
    let mut b = vec![];
    crate::python_json::write(&mut b, v, Some(2), true).expect("writing JSON to memory");
    String::from_utf8(b).unwrap()
}
pub fn write_settings(path: &Path, value: &Value, backup: bool) -> Result<bool> {
    let text = json_text(value);
    if path.exists() {
        if read(path)? == text {
            return Ok(false);
        }
        if backup {
            // The previous file is renamed in over the backup's own name, so
            // a symlink there is replaced rather than written through (a
            // deliberate difference: upstream's `shutil.copy2` follows it).
            let name = format!(
                "{}.graphicle-bak",
                path.file_name().unwrap().to_string_lossy()
            );
            let bytes = fs::read(path).map_err(crate::Error::from)?;
            let mode = fs::metadata(path)
                .ok()
                .and_then(|m| mode_of(&m))
                .map_or(paths::NewMode::Default, paths::NewMode::Bits);
            paths::replace_file(
                &path.with_file_name(&name),
                &format!(".{name}."),
                &bytes,
                mode,
            )
            .map_err(crate::Error::from)?;
        }
    }
    write(path, &text)?;
    Ok(true)
}
pub fn install_refs(dst: &Path, source: &Path) -> Result<()> {
    fn copy(src: &Path, dst: &Path) -> Result<()> {
        fs::create_dir_all(dst).map_err(crate::Error::from)?;
        for e in fs::read_dir(src).map_err(crate::Error::from)? {
            let e = e.map_err(crate::Error::from)?;
            let ft = e.file_type().map_err(crate::Error::from)?;
            if ft.is_symlink() {
                continue;
            }
            let out = dst.join(e.file_name());
            if ft.is_dir() {
                copy(&e.path(), &out)?;
            } else if ft.is_file() {
                fs::copy(e.path(), &out).map_err(crate::Error::from)?;
                let f = crate::fsutil::open_no_follow(&out).map_err(crate::Error::from)?;
                let mut permissions = f.metadata().map_err(crate::Error::from)?.permissions();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    permissions.set_mode(permissions.mode() | 0o200);
                }
                // Windows: clears the read-only attribute only; the lint's
                // world-writable concern is Unix's, which takes the branch above.
                #[cfg(not(unix))]
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                f.set_permissions(permissions).map_err(crate::Error::from)?;
            }
        }
        Ok(())
    }
    let dir = dst.parent().ok_or("Skill path needs a parent")?;
    let staging = references_staging(dir)?;
    let staged = staging.path().join("references");
    copy(source, &staged)?;
    swap_in_references(&staged, &dir.join("references"))
}
/// A private, randomly named directory beside a skill's `references/` to
/// stage it in (Graphify 0.9.95, #4513): created exclusively, mode 0700 on
/// Unix, as `mkdtemp` does, so a pre-created `references.tmp` symlink cannot
/// redirect the write. A fixed-name `references.tmp` an older release left as
/// a real directory is removed; a symlink there is left alone. The directory
/// is removed when the returned guard drops.
pub fn references_staging(dir: &Path) -> Result<tempfile::TempDir> {
    let legacy = dir.join("references.tmp");
    if !legacy.is_symlink() && legacy.is_dir() {
        let _ = fs::remove_dir_all(&legacy);
    }
    fs::create_dir_all(dir).map_err(crate::Error::from)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".references.").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(dir).map_err(crate::Error::from)
}
/// A file's mode bits (Unix only).
#[cfg(unix)]
fn mode_of(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}
#[cfg(not(unix))]
fn mode_of(_: &fs::Metadata) -> Option<u32> {
    None
}
/// Move the staged `references/` into place with one rename. A symlink at
/// `references` is unlinked, never followed into its target.
pub fn swap_in_references(staged: &Path, refs: &Path) -> Result<()> {
    if refs.is_symlink() {
        fs::remove_file(refs).map_err(crate::Error::from)?;
    } else {
        remove(refs)?;
    }
    fs::rename(staged, refs).map_err(crate::Error::from)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    /// references/ is staged in a private directory, as upstream's `mkdtemp`
    /// makes it (Graphify 0.9.95, #4513).
    #[test]
    fn references_stage_in_a_private_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let staging = references_staging(dir.path()).unwrap();
        let mode = fs::metadata(staging.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let name = staging.path().file_name().unwrap().to_string_lossy();
        assert!(
            name.starts_with(".references.") && name.ends_with(".tmp"),
            "{name}"
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// The link goes and the folder it names stays.
    #[test]
    fn a_link_to_a_folder_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("kept.txt"), "kept").unwrap();
        let link = dir.path().join("link");
        // A junction needs no right that an ordinary user lacks.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&folder)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(remove(&link).unwrap());
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(folder.join("kept.txt").is_file());
    }
}
