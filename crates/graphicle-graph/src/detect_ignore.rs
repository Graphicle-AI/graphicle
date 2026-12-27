// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/detect.py
//! Anchored ignore rules, tracked-file exemptions and reusable path predicates.
use crate::{
    Result, detect_types, fsutil,
    git_run::{Check, CheckedGit, GitUse, Kind, Refusal, Setting},
    io_compat, path_syntax, paths, process,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
    time::Duration,
};
pub type Patterns = Vec<(PathBuf, String)>;
pub type MatchCache = HashMap<PathBuf, bool>;
/// Default byte limit for repository ignore files when [`EncodingWarnings::max_bytes`]
/// is `None` (1 MiB).
const DEFAULT_IGNORE_MAX_BYTES: u64 = 1 << 20;

#[derive(Default)]
pub struct EncodingWarnings {
    pub warned: HashSet<String>,
    pub messages: Vec<String>,
    /// The largest ignore file [`Self::read`] reads, in bytes; a larger one
    /// (or one that keeps growing past it, such as a device) is an error.
    /// `None`: no limit for [`Self::read`]; repository ignore-file reads use
    /// [`DEFAULT_IGNORE_MAX_BYTES`] unless overridden here.
    pub max_bytes: Option<u64>,
}
impl EncodingWarnings {
    pub fn read(&mut self, path: &Path) -> Result<String> {
        // A link on the way to another machine is refused, not followed
        // (GHSA-g6c9-j4vm-mwq4).
        let raw = match self.max_bytes {
            None => fsutil::read_local(path),
            Some(max) => read_local_capped(path, max),
        }
        .map_err(|e| io_compat::read_error(&e, path))?;
        self.decode(path, raw)
    }
    fn read_ignore(&mut self, path: &Path) -> Result<String> {
        let max = self.max_bytes.unwrap_or(DEFAULT_IGNORE_MAX_BYTES);
        let raw = read_local_capped(path, max).map_err(|e| io_compat::read_error(&e, path))?;
        self.decode(path, raw)
    }
    /// [`Self::read`] for a file the user chose rather than one a repository
    /// names ([`fsutil::read_chosen`]): one on the user's own network share
    /// is read during a scan of another folder too.
    fn read_chosen(&mut self, path: &Path) -> Result<String> {
        let raw = fsutil::read_chosen(path).map_err(|e| io_compat::read_error(&e, path))?;
        self.decode(path, raw)
    }
    fn decode(&mut self, path: &Path, raw: Vec<u8>) -> Result<String> {
        let utf8 = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        if let Ok(text) = std::str::from_utf8(utf8) {
            return Ok(text.into());
        }
        if raw.starts_with(b"\xff\xfe") || raw.starts_with(b"\xfe\xff") {
            let le = raw.starts_with(b"\xff\xfe");
            if raw.len().is_multiple_of(2) {
                let units = raw[2..]
                    .chunks_exact(2)
                    .map(|b| {
                        if le {
                            u16::from_le_bytes([b[0], b[1]])
                        } else {
                            u16::from_be_bytes([b[0], b[1]])
                        }
                    })
                    .collect::<Vec<_>>();
                if let Ok(text) = String::from_utf16(&units) {
                    return Ok(text);
                }
            }
        }
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let fallback = locale
            .split_once('.')
            .map(|(_, v)| v.split('@').next().unwrap_or(v))
            .unwrap_or(if cfg!(windows) {
                "windows-1252"
            } else {
                "UTF-8"
            });
        let decoded = encoding_rs::Encoding::for_label(fallback.as_bytes()).and_then(|encoding| {
            let (text, _, errors) = encoding.decode(&raw);
            (!errors).then(|| text.into_owned())
        });
        let (text, encoding) = if let Some(text) = decoded {
            (text, fallback)
        } else {
            (raw.iter().map(|b| *b as char).collect(), "latin-1")
        };
        if self.warned.insert(fsutil::path_string(path)) {
            self.messages.push(format!("[graphicle] WARNING: {} is not valid UTF-8; read it as {encoding} instead. Re-save it as UTF-8 — patterns with non-ASCII characters may not match as written.",fsutil::path_string(path)));
        }
        Ok(text)
    }
}
/// [`fsutil::read_local`], reading at most `max` bytes: a file with more is
/// an error rather than read to its end.
fn read_local_capped(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = fsutil::open_local(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("larger than {max} bytes"),
        ));
    }
    Ok(bytes)
}
pub fn parse_gitignore_line(raw: &str) -> String {
    let line = raw
        .trim_end_matches(['\n', '\r'])
        .trim_start_matches(detect_types::py_space);
    if line.is_empty() || line.starts_with('#') {
        return String::new();
    }
    static INLINE: LazyLock<regex::Regex> =
        LazyLock::new(|| crate::regex_compat::compile(r"\s+#+[^\\].*$"));
    let line = INLINE.replace_all(line, "").replace("\\#", "#");
    // Spaces at the end go, but for one behind a backslash (upstream's
    // `(?<!\\) +$`, without a step for each pair of spaces).
    let kept = line.trim_end_matches(' ');
    let escaped = kept.len() < line.len() && kept.ends_with('\\');
    paths::nfc(&line[..kept.len() + usize::from(escaped)])
}
/// `_is_valid_git_marker` (Graphify 0.9.92, #4444): whether `dot_git` is a
/// `.git` git itself would accept. A directory needs `HEAD`, `objects/` and
/// `refs/`; a file (linked worktree, submodule) must start with `gitdir:`. An
/// empty or partial `.git`, such as one left in a home directory, is not a
/// repository and must not become the ignore-walk ceiling. No git subprocess.
pub fn is_valid_git_marker(dot_git: &Path) -> bool {
    if fsutil::link_points_remote(dot_git) {
        return false;
    }
    if dot_git.is_dir() {
        // Each part is checked for a link to another machine before it is
        // followed (GHSA-g6c9-j4vm-mwq4).
        let local = |part: &str| !fsutil::link_points_remote(&dot_git.join(part));
        return local("HEAD")
            && local("objects")
            && local("refs")
            && dot_git.join("HEAD").is_file()
            && dot_git.join("objects").is_dir()
            && dot_git.join("refs").is_dir();
    }
    if dot_git.is_file() {
        let mut head = Vec::with_capacity(7);
        return fs::File::open(dot_git)
            .and_then(|file| {
                std::io::Read::read_to_end(&mut std::io::Read::take(file, 7), &mut head)
            })
            .is_ok_and(|_| head == b"gitdir:");
    }
    false
}
/// `_find_vcs_root`: the first directory upward from `start` holding a VCS
/// marker; `.git` counts only when it is a valid repository marker (#4444).
pub fn find_vcs_root(start: &Path) -> Option<PathBuf> {
    let mut current = fsutil::resolve_missing(start).ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    loop {
        if detect_types::strings("_VCS_MARKERS").any(|m| {
            let marker = current.join(m);
            if fsutil::link_points_remote(&marker) {
                false
            } else if m == ".git" {
                is_valid_git_marker(&marker)
            } else {
                marker.exists()
            }
        }) {
            return Some(current);
        }
        if home.as_ref() == Some(&current) || current.parent().is_none() {
            return None;
        }
        current = current.parent()?.to_path_buf();
    }
}
/// [`git_check`] for commands that only read ([`GitUse::Read`]).
pub fn git_dir_is_local(root: &Path) -> bool {
    git_check(root, GitUse::Read).is_ok()
}
/// Whether git may be run in `root` for `uses`: the settings to give it, or
/// the reason for the user. Refused are the settings of the repository's own
/// configuration that would start a program ([`Kind`]), and git files that
/// lead to another machine (GHSA-g6c9-j4vm-mwq4), which is the case when the
/// `.git` git would find there, in `root` or the nearest folder above it, is
/// a file whose `gitdir:`, or the `commondir` that directory holds, names a
/// UNC path ([`fsutil::is_unc_like`]). git would open that path, and Windows
/// would then authenticate to the host it names. A repository whose `.git`
/// points there is read without git, as one with no git at all.
///
/// When `root` itself is on a network share (a folder the user chose
/// there; during a scan, [`fsutil::resolve_missing`] lets only the scan
/// root's own share through), git pointers and config values on that same
/// share are allowed ([`fsutil::leaves_share`]): git then reaches no machine
/// beyond the one the user chose. A pointer to any other host or share is
/// refused as before.
pub(crate) fn git_check(root: &Path, uses: GitUse) -> std::result::Result<Vec<String>, String> {
    let mut check = Check::new(uses);
    if git_folders_are_local(root, &mut check) {
        Ok(check.options)
    } else {
        Err(check.sentence(root))
    }
}
fn git_folders_are_local(root: &Path, check: &mut Check) -> bool {
    // git climbs from its working folder after `git -C root`: with links
    // resolved on Unix, as spelled on Windows. Both are checked.
    let Ok(resolved) = fsutil::resolve_missing(root) else {
        return false;
    };
    let spelled = absolute_lexical(root);
    // The share as spelled: resolving keeps a path on its own share, and on
    // Unix (where `//x` is the local `/x`) it drops the spelling.
    let home = fsutil::share_home(&spelled);
    let home = home.as_deref();
    git_dir_is_local_from(&resolved, home, check)
        && (spelled == resolved || git_dir_is_local_from(&spelled, home, check))
}
fn git_dir_is_local_from(root: &Path, home: Option<&str>, check: &mut Check) -> bool {
    for folder in root.ancestors() {
        let dot_git = folder.join(".git");
        if fsutil::link_points_remote(&dot_git) {
            return false;
        }
        if dot_git.is_dir() {
            // Links from the parts git looks at to another machine are
            // refused here, not climbed past.
            if !git_dir_files_are_local(&dot_git, folder, home, check) {
                return false;
            }
            // git passes over a `.git` folder that is not a repository and
            // keeps climbing, so the folders above are checked too.
            if git_takes_as_repository(&dot_git) {
                return true;
            }
        } else if dot_git.is_file() {
            return git_file_is_local(folder, &dot_git, home, check);
        }
        if !bare_probe_is_local(folder, home) {
            return false;
        }
        // A folder laid out as a git folder itself: git before 2.38, which
        // does not know `safe.bareRepository`, works in it by its own
        // configuration.
        if git_takes_as_repository(folder) && !git_dir_files_are_local(folder, folder, home, check)
        {
            return false;
        }
    }
    true
}
/// Whether git's test of `folder` itself as a bare repository stays local.
/// Where no `.git` stops its search, git tries each folder it climbs
/// through as a bare repository before it refuses one it was not told
/// about (`safe.bareRepository=explicit`): it reads `HEAD`, then the
/// `commondir` file, and looks at `objects/` and `refs/` in the folder that
/// file names. Any folder of a checkout can hold such files (a subfolder of
/// a plain clone included), so a `commondir` naming another machine, or a
/// link to one among those parts, is refused (GHSA-g6c9-j4vm-mwq4). Only a
/// folder holding a `HEAD` is looked at further.
fn bare_probe_is_local(folder: &Path, home: Option<&str>) -> bool {
    if fs::symlink_metadata(folder.join("HEAD")).is_err() {
        return true;
    }
    let mut commons = vec![folder.to_path_buf()];
    match fsutil::read_local(&folder.join("commondir")) {
        Ok(raw) => {
            // git drops the line endings only, and makes the rest a real
            // path (following links); text that is not Unicode is refused
            // rather than read differently.
            let Ok(text) = std::str::from_utf8(&raw) else {
                return false;
            };
            let value = text.trim_end_matches(['\n', '\r']);
            if value.contains('\0')
                || fsutil::spelling_leaves_share(home, value.as_bytes())
                || fsutil::spelling_leaves_share(home, value.trim().as_bytes())
            {
                return false;
            }
            if !value.is_empty() {
                commons = both_forms(&folder.join(value));
            }
        }
        Err(e) if fsutil::is_refusal(&e) => return false,
        Err(_) => (),
    }
    commons.iter().all(|common| {
        !fsutil::link_points_remote(common)
            && ["objects", "refs"].iter().all(|part| {
                both_forms(&common.join(part))
                    .iter()
                    .all(|path| !fsutil::link_points_remote(path))
            })
    })
}
/// A pointer file's value (`gitdir:`, `commondir`) as git reads it: the
/// line ending removed, nothing else. `None` when spaces remain at either
/// end, where git and a trimmed reading would name different folders.
fn pointer_value(raw: &str) -> Option<&str> {
    let value = raw.trim_end_matches(['\n', '\r']);
    // git reads the value as a C string, which ends at a NUL byte: a value
    // holding one names some other folder than the one checked here.
    (!value.is_empty() && value == value.trim() && !value.contains('\0')).then_some(value)
}
/// The `gitdir:` value of the `.git` file `dot_git`, read as
/// [`git_file_is_local`] reads it: one space after `gitdir:` at most, then
/// [`pointer_value`]. `None` when the file cannot be read (or lies behind a
/// link to another machine), has no `gitdir:` line, or holds a value git
/// would read differently.
fn gitdir_value(dot_git: &Path) -> Option<String> {
    let text = fsutil::read_local(dot_git).ok()?;
    // Text that is not Unicode names another folder than its replacement
    // characters would: no value.
    let text = String::from_utf8(text).ok()?;
    let value = text.strip_prefix("gitdir:")?;
    pointer_value(value.strip_prefix(' ').unwrap_or(value)).map(str::to_owned)
}
/// Whether git would stop its search at the `.git` folder `dot_git`, as
/// git's own test does: `HEAD` is a symbolic ref (`ref: refs/...`) or an
/// object name, and `objects/` and `refs/` exist (in the common directory
/// when `commondir` names one). Stricter than [`is_valid_git_marker`]: a
/// folder in doubt lets the check climb on, which only checks more.
fn git_takes_as_repository(dot_git: &Path) -> bool {
    // git accepts a `HEAD` link only when it points into `refs/`.
    let head_path = dot_git.join("HEAD");
    if fs::symlink_metadata(&head_path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        // The link's own text, compared as text (`refs` alone or `refs\x`
        // does not count).
        let into_refs = fs::read_link(&head_path).is_ok_and(|target| {
            target
                .to_str()
                .is_some_and(|text| text.starts_with("refs/") && !text.contains('\\'))
        });
        if !into_refs {
            return false;
        }
    } else {
        let Ok(head) = fsutil::read_local(&head_path) else {
            return false;
        };
        let head = String::from_utf8_lossy(&head);
        // git takes an object name only when the line ends right after it
        // (no space or `\r`).
        let name = head.split(['\n', '\0']).next().unwrap_or_default();
        let object_name =
            (name.len() == 40 || name.len() == 64) && name.bytes().all(|b| b.is_ascii_hexdigit());
        if !head.starts_with("ref: refs/") && !object_name {
            return false;
        }
    }
    let commons = match fsutil::read_local(&dot_git.join("commondir")) {
        Ok(raw) => {
            let Ok(raw) = String::from_utf8(raw) else {
                return false;
            };
            let Some(raw) = pointer_value(&raw) else {
                return false;
            };
            // Both readings of a value with `..` in it (see [`both_forms`])
            // must hold the repository for the climb to stop.
            both_forms(&dot_git.join(raw))
        }
        Err(e) if fsutil::is_refusal(&e) => return false,
        Err(_) => vec![dot_git.to_path_buf()],
    };
    commons.iter().all(|common| {
        ["objects", "refs"].iter().all(|part| {
            let path = common.join(part);
            !fsutil::link_points_remote(&path) && path.is_dir()
        })
    })
}
/// `path` and, when it differs, its lexical form (`..` applied to the text,
/// as Windows applies it before any link is followed, and as git applies it
/// to alternates on every platform). A check that follows links first
/// ([`fsutil::resolve_missing`]) reads the first; Windows opens the second.
/// Both are checked.
fn both_forms(path: &Path) -> Vec<PathBuf> {
    let lexical = absolute_lexical(path);
    if lexical == path {
        vec![lexical]
    } else {
        vec![path.to_path_buf(), lexical]
    }
}
fn git_file_is_local(root: &Path, dot_git: &Path, home: Option<&str>, check: &mut Check) -> bool {
    let text = match fsutil::read_local(dot_git) {
        Ok(text) => text,
        Err(e) if fsutil::is_refusal(&e) => return false,
        Err(_) => return true,
    };
    // git reads the bytes as they are: a value that is not Unicode would be
    // checked here under replacement characters, a folder git never opens,
    // so it is refused.
    let Ok(text) = String::from_utf8(text) else {
        return false;
    };
    let Some(value) = text.strip_prefix("gitdir:") else {
        return true;
    };
    // git keeps any further spaces as part of the path: a value with stray
    // spaces is refused rather than read differently from git.
    let Some(value) = pointer_value(value.strip_prefix(' ').unwrap_or(value)) else {
        return false;
    };
    let given = Path::new(value);
    // A linked worktree on a share names its git folder there, by its
    // network path: allowed on the user's own share only.
    if fsutil::leaves_share(home, given) {
        return false;
    }
    let gd = if given.is_absolute() {
        given.to_path_buf()
    } else {
        root.join(given)
    };
    // A value with `..` names one folder when links are followed first and
    // another when `..` is applied to the text (Windows): both are checked.
    both_forms(&gd)
        .iter()
        .all(|gd| !fsutil::link_points_remote(gd) && git_dir_files_are_local(gd, root, home, check))
}
/// Whether the files git reads from the git directory `gd` (whose work tree
/// is `top`) keep it local: none of the parts git opens first (`HEAD`,
/// `objects`, `refs`, `index`, `packed-refs`, here or in the common
/// directory) is a link to another machine, nor is any entry deeper in
/// either folder ([`GitTreeWalk`]); no `commondir` or
/// `objects/info/alternates` names another machine; no config (here or in
/// the common directory) includes another file (but the checkout action's
/// credentials, [`checkout_credentials`]) or holds a value naming another
/// machine; and no path-valued setting git reads (`core.worktree`,
/// `core.excludesFile`, `core.attributesFile`, `core.hooksPath`) leads there
/// through a link. git follows all of them, and an archive or vendored
/// checkout can ship any of them. `home`: the share the folder the user
/// chose is on, where pointers and values may lead ([`git_dir_is_local`]).
/// The settings that name programs are judged last ([`Check::allows`]).
fn git_dir_files_are_local(gd: &Path, top: &Path, home: Option<&str>, check: &mut Check) -> bool {
    let linked_away = |dir: &Path| {
        [
            "HEAD",
            "objects",
            "refs",
            "commondir",
            "index",
            "packed-refs",
        ]
        .iter()
        .any(|part| fsutil::link_points_remote(&dir.join(part)))
    };
    if linked_away(gd) {
        return false;
    }
    // `None`: the file, or a link on the way to it, is on another machine,
    // or its text is not Unicode (git would open the bytes as they are, not
    // the folder their replacement characters name).
    let text = |path: PathBuf| match fsutil::read_local(&path) {
        Ok(bytes) => String::from_utf8(bytes).ok(),
        Err(e) if fsutil::is_refusal(&e) => None,
        Err(_) => Some(String::new()),
    };
    // A quoted line is C-unquoted by git (`\134` is a backslash): refused
    // rather than unquoted here.
    let remote = |value: &str| {
        let value = value.trim();
        value.starts_with('"') || fsutil::spelling_leaves_share(home, value.as_bytes())
    };
    let Some(commondir) = text(gd.join("commondir")) else {
        return false;
    };
    if remote(&commondir) || (!commondir.is_empty() && pointer_value(&commondir).is_none()) {
        return false;
    }
    let commons = match commondir.trim() {
        "" => vec![gd.to_path_buf()],
        raw if Path::new(raw).is_absolute() => both_forms(Path::new(raw)),
        raw => both_forms(&gd.join(raw)),
    };
    let mut walk = GitTreeWalk::default();
    let too_large = |walk: &GitTreeWalk, check: &mut Check| {
        if walk.entries > GIT_TREE_ENTRIES {
            check.refuse(Refusal::TooLarge);
        }
        false
    };
    if !walk.is_local(gd) {
        return too_large(&walk, check);
    }
    let mut configs = vec![gd.join("config"), gd.join("config.worktree")];
    for common in &commons {
        if fsutil::link_points_remote(common) || linked_away(common) {
            return false;
        }
        let objects = common.join("objects");
        if !walk.is_local(common)
            || !alternates_are_local(&objects, 0, &mut HashMap::new(), &mut walk, &text, &remote)
        {
            return too_large(&walk, check);
        }
        configs.push(common.join("config"));
    }
    let mut paths = Vec::new();
    let mut settings = Vec::new();
    for config in &configs {
        let Some(facts) = git_config_paths(config) else {
            return false;
        };
        let mut read = vec![facts.clone()];
        for value in &facts.credentials {
            let Some(facts) = checkout_credentials(value, top, home) else {
                return false;
            };
            read.push(facts);
        }
        let shared = commons
            .iter()
            .any(|common| config == &common.join("config"));
        for facts in read {
            if facts
                .remote
                .iter()
                .any(|value| fsutil::spelling_leaves_share(home, value))
            {
                return false;
            }
            for setting in &facts.settings {
                if setting.kind.stops_every_use() {
                    return check.refuse(Refusal::Setting(setting.name.clone(), setting.kind));
                }
                settings.push(Setting {
                    shared,
                    ..setting.clone()
                });
            }
            // A folder further down is reached only through what stands
            // there: most values name nothing.
            let leads_away = facts.other.iter().any(|value| {
                let Ok(value) = std::str::from_utf8(value) else {
                    return false;
                };
                [top, gd].into_iter().any(|base| {
                    let path = base.join(value);
                    let first = Path::new(value)
                        .components()
                        .next()
                        .is_some_and(|first| base.join(first).symlink_metadata().is_ok());
                    first && fsutil::link_points_remote(&path)
                })
            });
            if leads_away {
                return false;
            }
            paths.extend(facts.paths.iter().cloned());
        }
    }
    if (check.uses == GitUse::WorkTrees || check.uses >= GitUse::Write)
        && !commons
            .iter()
            .all(|common| linked_worktrees_are_local(common, home))
    {
        return false;
    }
    config_paths_are_local(&paths, gd, top, home)
        && check.allows(&settings, &commons, &mut |check, source| {
            remote_source_is_local(source, top, home, check)
        })
}
/// Whether the folders of the work trees linked to the git folder `common`
/// are on this machine (or the user's own share): `git worktree` reads each
/// one's path from its `gitdir` file and looks at it.
fn linked_worktrees_are_local(common: &Path, home: Option<&str>) -> bool {
    let Ok(entries) = fs::read_dir(common.join("worktrees")) else {
        return true;
    };
    entries.flatten().all(|entry| {
        let linked = entry.path();
        let raw = match fsutil::read_local(&linked.join("gitdir")) {
            Ok(raw) => raw,
            Err(e) => return !fsutil::is_refusal(&e),
        };
        let Ok(text) = std::str::from_utf8(&raw) else {
            return false;
        };
        let value = text.trim();
        !value.contains('\0')
            && !fsutil::spelling_leaves_share(home, value.as_bytes())
            && both_forms(&linked.join(value))
                .iter()
                .all(|path| !fsutil::link_points_remote(path))
    })
}
/// Whether the repository on this machine that a remote's address `source`
/// names may be read by the `git-upload-pack` that git starts there: before
/// git 2.45 it fetched objects missing from that repository by its own
/// configuration. git tries the path itself, then with `.git` added.
fn remote_source_is_local(source: &str, top: &Path, home: Option<&str>, check: &mut Check) -> bool {
    // `file:///C:/x` names `C:/x`.
    let source = match source.strip_prefix('/') {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => source,
    };
    let path = top.join(source);
    if check.depth >= 4
        || fsutil::spelling_leaves_share(home, source.as_bytes())
        || fsutil::leaves_share(home, &path)
    {
        return false;
    }
    let mut named = path.clone().into_os_string();
    named.push(".git");
    // The source is only read: its own hooks, filters and signing play no
    // part, so no setting found there is passed on.
    let mut inner = Check::new(GitUse::Contents);
    inner.depth = check.depth + 1;
    [path, PathBuf::from(named)].iter().all(|path| {
        both_forms(path).iter().all(|path| {
            let dot_git = path.join(".git");
            if fsutil::link_points_remote(path) || fsutil::link_points_remote(&dot_git) {
                return false;
            }
            if dot_git.is_dir() && !git_dir_files_are_local(&dot_git, path, home, &mut inner)
                || dot_git.is_file() && !git_file_is_local(path, &dot_git, home, &mut inner)
            {
                return false;
            }
            !path.is_dir()
                || !git_takes_as_repository(path)
                || git_dir_files_are_local(path, path, home, &mut inner)
        })
    })
}
/// Entries one check of a repository's git folders looks at, at most; a
/// git folder holding more is refused rather than walked further (git is
/// then not run there, and the caller reads the folder without it).
const GIT_TREE_ENTRIES: usize = 200_000;
/// Folders deep, at most, below a git folder.
const GIT_TREE_DEPTH: usize = 32;
/// A walk of git folders (the git directory, the common directory and the
/// alternate object folders) that refuses any entry that is a link to
/// another machine (GHSA-g6c9-j4vm-mwq4). git opens files anywhere in them:
/// refs under `refs/`, packs and loose objects by name under `objects/`,
/// `info/*`, `shallow`, `sharedindex.*`, the state of a rebase or merge, and
/// any of them through a link. Only names and entry types are read (no
/// `stat` of plain entries); each link is resolved, and a local one to a
/// folder is walked where it leads. Each folder is walked once per check.
#[derive(Default)]
struct GitTreeWalk {
    /// Each folder with the place it was walked as: a folder listed only in
    /// part where it was first reached (an LFS fan-out folder) is walked
    /// again in full when a link elsewhere in the git folder leads to it.
    seen: HashSet<(PathBuf, GitPlace)>,
    entries: usize,
}
/// Where a folder lies in a git folder, for the parts the walk does not
/// list.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GitPlace {
    Top,
    Other,
    Lfs,
    LfsObjects,
    LfsFanOut,
    /// Checked as an entry (a link is resolved), not listed.
    Unlisted,
}
impl GitPlace {
    fn child(self, name: &std::ffi::OsStr) -> GitPlace {
        match (self, name.to_str()) {
            // A submodule's or a linked worktree's own git folder is read
            // through that checkout's `.git`, and checked there.
            (GitPlace::Top, Some("modules" | "worktrees")) => GitPlace::Unlisted,
            (GitPlace::Top, Some("lfs" | "annex")) => GitPlace::Lfs,
            (GitPlace::Lfs, Some("objects")) => GitPlace::LfsObjects,
            (GitPlace::LfsObjects, _) => GitPlace::LfsFanOut,
            // Git LFS's and git-annex's object stores
            // (`lfs/objects/ab/cd/<hash>`, `annex/objects/xx/yy/...`) are
            // listed two levels down only: git never opens them, and a large
            // store would cost more than the rest of the walk.
            (GitPlace::LfsFanOut | GitPlace::Unlisted, _) => GitPlace::Unlisted,
            _ => GitPlace::Other,
        }
    }
}
impl GitTreeWalk {
    /// Whether no entry under the git folder `dir` (resolved first) is a
    /// link to another machine, within the walk's bounds.
    fn is_local(&mut self, dir: &Path) -> bool {
        match fsutil::resolve_missing(dir) {
            Ok(real) => self.folder_is_local(&real, 0, GitPlace::Top),
            Err(_) => false,
        }
    }
    fn folder_is_local(&mut self, dir: &Path, depth: usize, place: GitPlace) -> bool {
        if depth > GIT_TREE_DEPTH {
            return false;
        }
        if !self.seen.insert((dir.to_path_buf(), place)) {
            return true;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            // A file is not walked; a folder that cannot be listed is not
            // taken as free of links.
            Err(_) => return !dir.is_dir(),
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            self.entries += 1;
            if self.entries > GIT_TREE_ENTRIES {
                return false;
            }
            let Ok(kind) = entry.file_type() else {
                return false;
            };
            let next = place.child(&entry.file_name());
            let real = if kind.is_symlink() {
                // A link that leads to another machine, or that cannot be
                // resolved (a loop), is refused.
                match fsutil::resolve_missing(&entry.path()) {
                    Ok(real) => real,
                    Err(_) => return false,
                }
            } else if kind.is_dir() {
                entry.path()
            } else {
                continue;
            };
            if next != GitPlace::Unlisted
                && real.is_dir()
                && !self.folder_is_local(&real, depth + 1, next)
            {
                return false;
            }
        }
        true
    }
}
/// Whether the alternate object folders git reads from `objects` stay
/// local: each line of `info/alternates`, taken relative to `objects` as git
/// takes it, may not name another machine or pass through a link to one, no
/// entry of an alternate folder may be a link to one ([`GitTreeWalk`]), and
/// the alternates of each alternate are checked in turn, to the depth git
/// follows: git reads the file of an alternate five levels down, then
/// ignores its lines.
fn alternates_are_local(
    objects: &Path,
    depth: usize,
    seen: &mut HashMap<PathBuf, usize>,
    walk: &mut GitTreeWalk,
    text: &dyn Fn(PathBuf) -> Option<String>,
    remote: &dyn Fn(&str) -> bool,
) -> bool {
    // Each folder is checked again only when reached at a smaller depth,
    // where git follows more of the chain; more than 256 folders in all are
    // refused rather than walked.
    if seen.get(objects).is_some_and(|known| *known <= depth) {
        return true;
    }
    seen.insert(objects.to_path_buf(), depth);
    if seen.len() > 256 {
        return false;
    }
    let Some(alternates) = text(objects.join("info/alternates")) else {
        return false;
    };
    if depth > 5 {
        return true;
    }
    // git reads the file as a C string, which ends at a NUL byte.
    if alternates.contains('\0') {
        return false;
    }
    // git appends a relative line to the folder's real path and then
    // applies `..` to the text.
    let Ok(base) = fsutil::resolve_missing(objects) else {
        return false;
    };
    // git splits the file at `\n` only: a `\r` stays part of the line,
    // which is then refused below as one that differs from its trimmed form.
    alternates.split('\n').all(|line| {
        if line.is_empty() || line.starts_with('#') {
            return true;
        }
        walk.entries += 1;
        if walk.entries > GIT_TREE_ENTRIES {
            return false;
        }
        // git takes the line as it is, spaces included: a line that does
        // not equal its trimmed form is refused rather than guessed at.
        if line != line.trim() || remote(line) {
            return false;
        }
        both_forms(&base.join(line))
            .iter()
            .all(|form| match fsutil::resolve_missing(form) {
                Ok(alternate) => {
                    walk.is_local(&alternate)
                        && alternates_are_local(&alternate, depth + 1, seen, walk, text, remote)
                }
                Err(_) => false,
            })
    })
}
/// One path-valued setting: its key (lowercased) and value.
type ConfigPath = (Vec<u8>, Vec<u8>);
/// What [`git_config_paths`] finds in a config file that keeps git local.
#[derive(Default)]
struct ConfigFacts {
    /// The path-valued settings ([`PATH_KEYS`]).
    paths: Vec<ConfigPath>,
    /// Every other value that could be the name of a file.
    other: Vec<Vec<u8>>,
    /// Every value (without git's path magic) spelled as a path on another
    /// machine: the caller refuses the file unless each one is on the share
    /// the user chose ([`fsutil::spelling_leaves_share`]).
    remote: Vec<Vec<u8>>,
    /// The settings that can make git start a program or reach a host.
    settings: Vec<Setting>,
    /// The credentials files of GitHub's checkout action it includes
    /// ([`names_checkout_credentials`]), checked by the caller
    /// ([`checkout_credentials`]).
    credentials: Vec<Vec<u8>>,
}
/// The path-valued settings checked for links ([`config_paths_are_local`]):
/// `git status` reads the excludes and attributes files and works in
/// `core.worktree`; the hook commands use `core.hooksPath`; `git diff`
/// reads the order file and `git log` the mailmap.
const PATH_KEYS: [&[u8]; 6] = [
    b"core.worktree",
    b"core.excludesfile",
    b"core.attributesfile",
    b"core.hookspath",
    b"diff.orderfile",
    b"mailmap.file",
];
/// Whether a value may be the name of a file: not empty, a number, a word
/// for true or false, an address or a ref.
fn could_name_a_file(value: &[u8]) -> bool {
    !value.iter().all(u8::is_ascii_digit)
        && !value.eq_ignore_ascii_case(b"true")
        && !value.eq_ignore_ascii_case(b"false")
        && !value.starts_with(b"refs/")
        && !value.starts_with(b"+refs/")
        && !value.windows(3).any(|part| part == b"://")
        && !value.contains(&0)
}
/// Whether a config entry is one that GitHub's checkout action (v6 and
/// later) writes for its token: `includeIf.gitdir:<folder>.path`, naming a
/// file `git-credentials-<id>.config` by its full path. Without it, every
/// checkout made in GitHub Actions would lose git.
fn names_checkout_credentials(key: &[u8], value: &[u8]) -> bool {
    let name = value
        .iter()
        .rposition(|b| *b == b'/' || (cfg!(windows) && *b == b'\\'))
        .map_or(&b""[..], |at| &value[at + 1..]);
    key.starts_with(b"includeif.gitdir:")
        && key.ends_with(b".path")
        && name
            .strip_prefix(b"git-credentials-")
            .and_then(|rest| rest.strip_suffix(b".config"))
            .is_some_and(|id| {
                !id.is_empty() && id.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
            })
}
/// What a credentials file `value` ([`names_checkout_credentials`]) of a
/// repository with the work tree `top` holds; `None` refuses it. It is a
/// file on this machine (or the user's own share), or absent, as the one the
/// action names for a container is outside it; its path has no `..`; and it
/// is held to the same rules as the config that names it, and includes
/// nothing itself.
fn checkout_credentials(
    value: &[u8],
    top: &Path,
    home: Option<&str>,
) -> Option<std::sync::Arc<ConfigFacts>> {
    let path = Path::new(std::str::from_utf8(value).ok()?);
    // On Windows `/x` has no drive: git takes the work tree's.
    if !path.has_root() || fsutil::leaves_share(home, path) {
        return None;
    }
    let forms = both_forms(&top.join(path));
    let [file] = forms.as_slice() else {
        return None;
    };
    if fsutil::link_points_remote(file) {
        return None;
    }
    match fs::metadata(file) {
        Ok(meta) if !meta.is_file() => return None,
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return None,
    }
    git_config_paths(file).filter(|facts| facts.credentials.is_empty())
}
/// What a git config file holds for the checks here; `None` when git cannot
/// read it. git itself reads
/// it (`--no-includes`, so nothing else is opened), since its quoting,
/// continued lines and byte order mark are easy to read differently. The
/// facts are the settings that can make git start a program or read another
/// file ([`Kind`]; the checkout action's `includeIf`,
/// [`names_checkout_credentials`], is kept apart), the file's path-valued settings ([`PATH_KEYS`]), checked by the
/// caller against links, and its values that name a network path, which the
/// caller refuses unless they are on the user's own share. The answer is
/// kept per file content, as a sync and each answer ask again.
fn git_config_paths(path: &Path) -> Option<std::sync::Arc<ConfigFacts>> {
    type Known = HashMap<(PathBuf, u64), Option<std::sync::Arc<ConfigFacts>>>;
    static SEEN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);
    let Ok(real) = fsutil::resolve_missing(path) else {
        return None;
    };
    if !real.is_file() {
        return Some(Default::default());
    }
    let content = read_local_capped(&real, 1 << 20).ok()?;
    let key = (real.clone(), {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        content.hash(&mut hasher);
        hasher.finish()
    });
    if let Some(known) = SEEN.lock().ok().and_then(|seen| seen.get(&key).cloned()) {
        return known;
    }
    // Run from an empty folder of our own, which is also given as the git
    // folder: `git config` looks for a repository in its working folder
    // first, and the process's own working folder may be the repository
    // itself. With `GIT_DIR` set git searches nowhere, so no folder above is
    // read either (the search limit stays as a second guard where its
    // value cannot be split).
    let probe = git_probe_folder()?;
    let mut command = Command::new("git");
    command
        .args(fsutil::GIT_SAFE_ARGS)
        .args(["config", "--no-includes", "--list", "-z", "--file"])
        .arg(&real)
        .current_dir(&probe)
        .env("GIT_DIR", &probe);
    match ceiling_value(probe.parent().unwrap_or(&probe)) {
        Some(ceiling) => command.env("GIT_CEILING_DIRECTORIES", ceiling),
        None => command.env_remove("GIT_CEILING_DIRECTORIES"),
    };
    let run = process::capture(&mut command, Duration::from_secs(10));
    let known = match run {
        Ok(output) if output.success => {
            let mut paths = Vec::new();
            let mut remote = Vec::new();
            let mut other = Vec::new();
            let mut settings = Vec::new();
            let mut credentials = Vec::new();
            let readable = output
                .stdout
                .split(|b| *b == 0)
                .filter(|e| !e.is_empty())
                .all(|entry| {
                    let (key, value) = match entry.iter().position(|b| *b == b'\n') {
                        Some(at) => (&entry[..at], &entry[at + 1..]),
                        None => (entry, &entry[entry.len()..]),
                    };
                    // A name that is not Unicode is not judged here.
                    let Ok(name) = std::str::from_utf8(key) else {
                        return false;
                    };
                    let key = key.to_ascii_lowercase();
                    if PATH_KEYS.contains(&key.as_slice()) {
                        paths.push((key.clone(), value.to_vec()));
                    } else if could_name_a_file(value) {
                        other.push(value.to_vec());
                    }
                    let path = without_path_magic(value.trim_ascii());
                    if fsutil::remote_spelling(path) {
                        remote.push(path.to_vec());
                    }
                    if names_checkout_credentials(&key, value) {
                        credentials.push(value.to_vec());
                        return true;
                    }
                    if let Some(kind) = Kind::of(&name.to_ascii_lowercase(), value.trim_ascii()) {
                        settings.push(Setting {
                            name: name.to_owned(),
                            kind,
                            value: value.trim_ascii().to_vec(),
                            shared: false,
                        });
                    }
                    true
                });
            readable.then(|| {
                std::sync::Arc::new(ConfigFacts {
                    paths,
                    remote,
                    other,
                    settings,
                    credentials,
                })
            })
        }
        // git cannot read it: do not run git on it.
        Ok(_) => None,
        // No git, a timeout or a failed start: git is not run on it, and the
        // answer is not kept, so a later call asks again.
        Err(_) => return None,
    };
    const MAX_GIT_CONFIG_CACHE: usize = 4096;
    if let Ok(mut seen) = SEEN.lock() {
        if seen.len() >= MAX_GIT_CONFIG_CACHE && !seen.contains_key(&key) {
            seen.clear();
        }
        seen.insert(key, known.clone());
    }
    known
}
/// `GIT_CEILING_DIRECTORIES` for `folder`, or `None` when its text holds
/// the list separator (`:` on Unix, `;` on Windows) and git would read it as
/// several folders.
fn ceiling_value(folder: &Path) -> Option<&std::ffi::OsStr> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    let text = folder.as_os_str();
    (!text.to_string_lossy().contains(separator)).then_some(text)
}
/// Whether the path-valued settings of a git directory `gd` (work tree
/// `top`) lead nowhere through a link to another machine: `core.worktree`
/// taken relative to `gd`, the others relative to the work tree (`top`, or
/// the configured `core.worktree`), as git takes them, each in both its
/// readings ([`both_forms`]). A value under the user's home (`~`) or git's
/// own install folder (`%(prefix)/` with a relative rest) is not the
/// repository's to point elsewhere; git expands those in the paths it reads
/// as path names only, not in `core.worktree`, which it takes as written.
/// `git config --list` prints a value with its quoted spaces, which git
/// keeps: the value is checked as printed and trimmed.
fn config_paths_are_local(
    settings: &[ConfigPath],
    gd: &Path,
    top: &Path,
    home: Option<&str>,
) -> bool {
    // `Err`: refused (a value that cannot be read as a path here).
    let readings = |key: &[u8], value: &[u8]| -> std::result::Result<Vec<PathBuf>, ()> {
        let mut forms: Vec<&[u8]> = vec![value];
        let trimmed = value.trim_ascii();
        if trimmed != value {
            forms.push(trimmed);
        }
        let worktree = key == b"core.worktree";
        if !worktree {
            // `:(optional)` and the like, with and without the spaces after it.
            for form in forms.clone() {
                if let Some(rest) = form.strip_prefix(b":(")
                    && let Some(at) = rest.iter().position(|b| *b == b')')
                {
                    forms.push(&rest[at + 1..]);
                    forms.push(rest[at + 1..].trim_ascii_start());
                }
            }
        }
        let mut paths = Vec::new();
        for form in forms {
            let form = if worktree {
                form
            } else {
                let (rest, prefixed) = match form.strip_prefix(b"%(prefix)/") {
                    Some(rest) => (rest, true),
                    None => (form, false),
                };
                let git_absolute = rest.first() == Some(&b'/')
                    || (cfg!(windows)
                        && (rest.first() == Some(&b'\\')
                            || (rest.len() >= 2
                                && rest[0].is_ascii_alphabetic()
                                && rest[1] == b':')));
                // `~/...`: under the user's home, which may be on a share;
                // a `..` or a link there must not lead to another machine.
                if !prefixed && let Some(below) = below_home(rest) {
                    if !home_value_stays(below) {
                        return Err(());
                    }
                    continue;
                }
                // `~user/...` (another account's home) is not checked here:
                // it is refused rather than left to git.
                if !prefixed && rest.starts_with(b"~") {
                    return Err(());
                }
                if prefixed && !git_absolute {
                    continue;
                }
                rest
            };
            if form.is_empty() {
                continue;
            }
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                PathBuf::from(std::ffi::OsStr::from_bytes(form))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(std::str::from_utf8(form).map_err(|_| ())?);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        Ok(paths)
    };
    let mut tops = vec![top.to_path_buf()];
    for (key, value) in settings {
        if key == b"core.worktree" {
            match readings(key, value) {
                Ok(paths) => tops.extend(paths.iter().map(|path| gd.join(path))),
                Err(()) => return false,
            }
        }
    }
    settings.iter().all(|(key, value)| {
        let Ok(paths) = readings(key, value) else {
            return false;
        };
        let bases = if key == b"core.worktree" {
            vec![gd.to_path_buf()]
        } else {
            tops.clone()
        };
        paths.iter().all(|path| {
            bases.iter().all(|base| {
                both_forms(&base.join(path)).iter().all(|form| {
                    !fsutil::leaves_share(home, form) && !fsutil::link_points_remote(form)
                })
            })
        })
    })
}
/// The rest of a config value git expands under the user's home (`~` or
/// `~/rest`; `~\rest` on Windows too), or `None` for any other value.
fn below_home(value: &[u8]) -> Option<&[u8]> {
    if value == b"~" {
        return Some(&[]);
    }
    let rest = value.strip_prefix(b"~")?;
    let sep = rest.first() == Some(&b'/') || (cfg!(windows) && rest.first() == Some(&b'\\'));
    sep.then(|| &rest[1..])
}
/// Whether `rest`, a path a repository's config names under the user's
/// home (`~/rest`, which git expands from `HOME`), stays off other
/// machines in both its readings ([`both_forms`]): the home is the user's
/// own and may be on a share, but a `..` or a link below it must not lead
/// to another machine or share ([`fsutil::chosen_folder_leads_away`]). With
/// no home known, git cannot expand the value either.
fn home_value_stays(rest: &[u8]) -> bool {
    // git appends the rest to the home as text: a rest that is itself
    // rooted (`~//host/share`, `~/C:/x`) would not stay below it.
    #[cfg(unix)]
    let rest = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(rest))
    };
    #[cfg(not(unix))]
    let Ok(rest) = std::str::from_utf8(rest).map(Path::new) else {
        return false;
    };
    if rest.components().any(|part| {
        matches!(
            part,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        )
    }) {
        return false;
    }
    // Every home git may take: `HOME` when it is set (an empty one makes
    // the value absolute, so it is refused), and on Windows without `HOME`
    // both `HOMEDRIVE` + `HOMEPATH` and the profile folder. No home known:
    // refused rather than guessed.
    let mut homes: Vec<PathBuf> = Vec::new();
    match std::env::var_os("HOME") {
        Some(home) if home.is_empty() => return false,
        Some(home) => homes.push(PathBuf::from(home)),
        None => {
            #[cfg(windows)]
            {
                if let (Some(drive), Some(path)) =
                    (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
                {
                    let mut joined = drive;
                    joined.push(path);
                    if !joined.is_empty() {
                        homes.push(PathBuf::from(joined));
                    }
                }
                if let Some(profile) = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
                    homes.push(PathBuf::from(profile));
                }
            }
        }
    }
    !homes.is_empty()
        && homes.iter().all(|home| {
            both_forms(&home.join(rest))
                .iter()
                .all(|form| !fsutil::chosen_folder_leads_away(form))
        })
}
/// An empty folder of this process's own, created with a random name in the
/// temporary folder (left there, empty, at exit), for running `git config --file` outside
/// any repository.
pub(crate) fn git_probe_folder() -> Option<PathBuf> {
    // The folder is held open on Unix, so its inode number is not given to
    // a folder made later under the same name.
    type Held = (tempfile::TempDir, Option<(u64, u64)>, Option<fs::File>);
    static FOLDER: Mutex<Option<Held>> = Mutex::new(None);
    let mut folder = FOLDER.lock().ok()?;
    // Made again, under a new random name, when a temporary-folder cleaner
    // has removed it: never re-created under a name others have seen, and
    // never a folder or link someone else has since put under that name.
    let same = folder
        .as_ref()
        .is_some_and(|(dir, made, _)| folder_identity(dir.path()).is_some_and(|now| now == *made));
    if !same {
        // What now has the old name may belong to someone else: it is left
        // alone, not removed.
        if let Some((old, _, _)) = folder.take() {
            std::mem::forget(old);
        }
        *folder = tempfile::Builder::new()
            .prefix("graphicle-git-probe-")
            .tempdir()
            .ok()
            .and_then(|dir| {
                let open = if cfg!(unix) {
                    fs::File::open(dir.path()).ok()
                } else {
                    None
                };
                folder_identity(dir.path()).map(|made| (dir, made, open))
            });
    }
    folder.as_ref().map(|(dir, _, _)| dir.path().to_path_buf())
}
/// `Some` when `path` is a folder itself (not a link to one), with its device
/// and inode number on Unix, which tell one folder from another made later
/// under the same name.
fn folder_identity(path: &Path) -> Option<Option<(u64, u64)>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(Some((meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        Some(None)
    }
}
/// A config path value without git's leading path magic, such as
/// `:(optional)` (git 2.52), which git strips before it reads the path.
fn without_path_magic(value: &[u8]) -> &[u8] {
    let value = without_optional_magic(value);
    // git puts its install folder in place of `%(prefix)/`, but keeps the
    // rest as written when the rest is itself absolute (`//host/share`).
    value.strip_prefix(b"%(prefix)/").unwrap_or(value)
}
/// A config path value without a leading `:(...)` magic (git 2.52).
fn without_optional_magic(value: &[u8]) -> &[u8] {
    match value.strip_prefix(b":(") {
        Some(rest) => rest
            .iter()
            .position(|b| *b == b')')
            .map_or(value, |at| rest[at + 1..].trim_ascii_start()),
        None => value,
    }
}
pub fn absolute_lexical(path: &Path) -> PathBuf {
    let p = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    PathBuf::from(paths::normpath(&fsutil::path_string(&p)))
}
pub fn path_identity(path: &Path) -> String {
    let absolute = fsutil::path_string(&absolute_lexical(path));
    paths::nfc(&if cfg!(windows) {
        absolute.to_lowercase().replace('/', "\\")
    } else {
        absolute
    })
}
pub fn git_tracked_path_keys(root: &Path) -> (HashSet<String>, HashSet<String>) {
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    let Ok(root) = fsutil::resolve_missing(root) else {
        return (files, dirs);
    };
    let Some(vcs) = find_vcs_root(&root) else {
        return (files, dirs);
    };
    let Ok(git) = CheckedGit::open(&vcs, GitUse::Read) else {
        return (files, dirs);
    };
    if !vcs.join(".git").exists() {
        return (files, dirs);
    }
    let run = process::capture(
        git.command(Command::new("git"))
            .args(["ls-files", "-z", "--cached"]),
        Duration::from_secs(30),
    );
    let Ok(output) = run else {
        return (files, dirs);
    };
    if !output.success {
        return (files, dirs);
    }
    for raw in output.stdout.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(raw).to_os_string()
        };
        #[cfg(not(unix))]
        let name = std::ffi::OsString::from(String::from_utf8_lossy(raw).into_owned());
        let path = absolute_lexical(&vcs.join(name));
        // A tracked symbolic link to another machine is not followed.
        if !path.starts_with(&root) || !fsutil::may_follow(&path) || !path.is_file() {
            continue;
        }
        files.insert(path_identity(&path));
        let mut parent = path.parent();
        while let Some(p) = parent {
            if p == root {
                break;
            }
            if !dirs.insert(path_identity(p)) {
                break;
            }
            parent = p.parent();
        }
    }
    (files, dirs)
}
pub fn git_info_exclude(root: &Path) -> Option<PathBuf> {
    let git = root.join(".git");
    if fsutil::link_points_remote(&git) {
        return None;
    }
    let directory = if git.is_dir() {
        git
    } else if git.is_file() {
        // The `gitdir:` and `commondir` values are read as git reads them
        // ([`gitdir_value`], [`pointer_value`]): a value git would read
        // differently names no exclude file.
        let gd = gitdir_value(&git)?;
        let given = Path::new(&gd);
        // A UNC gitdir or commondir would make Windows authenticate to the
        // host it names when looked at (Graphify 0.9.115, GHSA-g6c9-j4vm-mwq4):
        // such a repository has no exclude file, unless it stays on the
        // share the repository itself is on ([`git_dir_is_local`]).
        let home = fsutil::share_home(root);
        if fsutil::leaves_share(home.as_deref(), given) {
            return None;
        }
        let gd = if given.is_absolute() {
            given.to_path_buf()
        } else {
            fsutil::resolve_missing(&root.join(given)).ok()?
        };
        // Both readings of a `..` in an absolute `gitdir:` (links first,
        // and the text as Windows reads it), as for the exclude file below.
        if both_forms(&gd)
            .iter()
            .any(|form| fsutil::link_points_remote(form))
        {
            return None;
        }
        let common = gd.join("commondir");
        let text = match fsutil::read_local(&common) {
            Ok(bytes) => String::from_utf8(bytes).ok()?,
            Err(e) if fsutil::is_refusal(&e) => return None,
            Err(_) => String::new(),
        };
        if text.is_empty() {
            gd
        } else {
            let cd = Path::new(pointer_value(&text)?);
            if fsutil::leaves_share(home.as_deref(), cd) {
                return None;
            }
            if cd.is_absolute() {
                cd.to_path_buf()
            } else {
                fsutil::resolve_missing(&gd.join(cd)).ok()?
            }
        }
    } else {
        return None;
    };
    let exclude = directory.join("info/exclude");
    // An absolute `gitdir:` or `commondir` is kept as written, so a `..` in
    // it is applied where links lead here and to the text by Windows: both
    // readings must stay local before the file is looked at.
    let local = both_forms(&exclude)
        .iter()
        .all(|form| !fsutil::link_points_remote(form));
    (local && exclude.is_file()).then_some(exclude)
}
pub fn load_dir_own_ignore(
    path: &Path,
    gitignore: bool,
    warnings: &mut EncodingWarnings,
) -> Result<Patterns> {
    let mut patterns = vec![];
    let names: &[&str] = if gitignore {
        &[".gitignore", ".graphicleignore"]
    } else {
        &[".graphicleignore"]
    };
    for name in names {
        let file = path.join(name);
        // An ignore file that is, or lies behind, a link to another machine
        // is neither followed nor read (GHSA-g6c9-j4vm-mwq4).
        if !fsutil::link_points_remote(&file) && file.exists() {
            for raw in fsutil::split_lines(&warnings.read_ignore(&file)?) {
                let line = parse_gitignore_line(raw);
                if !line.is_empty() {
                    patterns.push((path.to_path_buf(), line));
                }
            }
        }
    }
    Ok(patterns)
}
/// `_git_global_excludes` (0.9.86, #4335): git's user-wide excludes file
/// (`core.excludesFile`, asked with `--path` so `~` is expanded), else git's
/// default `$XDG_CONFIG_HOME/git/ignore` or `~/.config/git/ignore`. Only inside
/// a git repo, like git; `None` when there is no such file.
pub fn git_global_excludes(vcs_root: &Path) -> Option<PathBuf> {
    global_excludes(vcs_root, &UserConfig::current()).map(|found| found.path)
}
/// Where git finds the user's own settings: the home folder, the XDG
/// config folder and, for tests only, the user-wide config file.
#[derive(Clone, Default)]
struct UserConfig {
    home: Option<std::ffi::OsString>,
    xdg: Option<std::ffi::OsString>,
    /// `GIT_CONFIG_GLOBAL` for git (with no system config), and `HOME` and
    /// `XDG_CONFIG_HOME` from the fields above; `None`: git's own
    /// environment.
    global: Option<std::ffi::OsString>,
}
impl UserConfig {
    fn current() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            xdg: std::env::var_os("XDG_CONFIG_HOME"),
            global: None,
        }
    }
}
/// The excludes file [`git_global_excludes`] finds, and whether the user
/// chose it.
struct GlobalExcludes {
    path: PathBuf,
    users: bool,
}
/// Who chose the excludes file decides where it may be (GHSA-g6c9-j4vm-mwq4).
///
/// - The user: a `core.excludesFile` set with an absolute path (or `~`) in
///   the user's own config (git's `global`, `system` or `command` scope:
///   `~/.gitconfig`, the system file, `-c` or `GIT_CONFIG_*` variables), or
///   git's default file under `$XDG_CONFIG_HOME` or `$HOME`. A repository
///   cannot set any of these. Such a file may be on a network share (a home
///   folder on a share is common on Windows domains): it is looked at and
///   read during a scan of another folder too, and only a link on the way to
///   another machine or share is refused ([`fsutil::chosen_folder_leads_away`]).
///   Refusing it would drop the user's own excludes without a word, so files
///   the user excluded would be indexed.
/// - The repository: a value from its own config (`local` or `worktree`
///   scope, or a scope this git does not report), and any relative value,
///   which git takes under the repository. Such a file is never looked at on
///   another machine, and a link to one is refused, as before.
fn global_excludes(vcs_root: &Path, user: &UserConfig) -> Option<GlobalExcludes> {
    let git = CheckedGit::open(vcs_root, GitUse::Query).ok()?;
    if !vcs_root.join(".git").exists() {
        return None;
    }
    let run = |show_scope: bool| {
        let mut command = git.command(Command::new("git"));
        command
            .arg("config")
            .args(show_scope.then_some("--show-scope"))
            .args(["--path", "--get", "core.excludesFile"]);
        if let Some(global) = &user.global {
            command
                .env("GIT_CONFIG_GLOBAL", global)
                .env("GIT_CONFIG_NOSYSTEM", "1");
            for (name, value) in [("HOME", &user.home), ("XDG_CONFIG_HOME", &user.xdg)] {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
        }
        process::capture(&mut command, Duration::from_secs(10)).ok()
    };
    let text = |stdout: &[u8]| {
        String::from_utf8_lossy(stdout)
            .trim_matches(detect_types::py_space)
            .to_owned()
    };
    // (scope, value). git before 2.26 has no `--show-scope` (a usage error,
    // status 129): the value is then asked without it and counts as the
    // repository's. Status 1: no value is set.
    let configured = match run(true) {
        Some(output) if output.success => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            stdout
                .split_once('\t')
                .map(|(scope, value)| (scope.to_owned(), text(value.as_bytes())))
        }
        Some(output) if output.code == Some(1) => None,
        _ => run(false)
            .filter(|output| output.success)
            .map(|output| (String::new(), text(&output.stdout))),
    }
    .filter(|(_, value)| !value.is_empty());
    let home = || user.home.clone().map(PathBuf::from).unwrap_or_default();
    let (path, users) = match configured {
        Some((scope, configured)) => {
            let users = matches!(scope.as_str(), "global" | "system" | "command");
            let path = if configured == "~" {
                home()
            } else if let Some(rest) = configured.strip_prefix("~/") {
                home().join(rest)
            } else {
                PathBuf::from(&configured)
            };
            if path.is_absolute() {
                (path, users)
            } else {
                (vcs_root.join(path), false)
            }
        }
        None => {
            let base = user
                .xdg
                .clone()
                .filter(|xdg| !xdg.is_empty() && Path::new(xdg).is_absolute())
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(".config"));
            let path = base.join("git").join("ignore");
            // Without a home folder the default is a relative path, which
            // would be taken in the working folder: not the user's choice.
            let users = path.is_absolute();
            (path, users)
        }
    };
    let usable = if users {
        !fsutil::chosen_folder_leads_away(&path) && path.is_file()
    } else {
        !fsutil::is_unc_like(&path) && !fsutil::link_points_remote(&path) && path.is_file()
    };
    usable.then_some(GlobalExcludes { path, users })
}
pub fn load_ignore_file(
    root: &Path,
    gitignore: bool,
    warnings: &mut EncodingWarnings,
) -> Result<Patterns> {
    load_ignore_file_for(root, gitignore, warnings, &UserConfig::current())
}
/// [`load_ignore_file`] with the user's settings found in `user`.
fn load_ignore_file_for(
    root: &Path,
    gitignore: bool,
    warnings: &mut EncodingWarnings,
    user: &UserConfig,
) -> Result<Patterns> {
    let root = fsutil::resolve_missing(root).map_err(crate::Error::from)?;
    let ceiling = find_vcs_root(&root).unwrap_or_else(|| root.clone());
    let mut dirs = vec![];
    let mut current = root;
    loop {
        dirs.push(current.clone());
        if current == ceiling {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.into();
    }
    dirs.reverse();
    let mut patterns = vec![];
    // git's user-wide excludes rank below info/exclude: first of all,
    // anchored at the VCS root like info/exclude (0.9.86, #4335).
    if let Some(global) = gitignore.then(|| global_excludes(&ceiling, user)).flatten() {
        let text = if global.users {
            warnings.read_chosen(&global.path)?
        } else {
            warnings.read_ignore(&global.path)?
        };
        for raw in fsutil::split_lines(&text) {
            let line = parse_gitignore_line(raw);
            if !line.is_empty() {
                patterns.push((ceiling.clone(), line));
            }
        }
    }
    if let Some(exclude) = gitignore.then(|| git_info_exclude(&ceiling)).flatten() {
        for raw in fsutil::split_lines(&warnings.read_ignore(&exclude)?) {
            let line = parse_gitignore_line(raw);
            if !line.is_empty() {
                patterns.push((ceiling.clone(), line));
            }
        }
    }
    for path in dirs {
        patterns.extend(load_dir_own_ignore(&path, gitignore, warnings)?);
    }
    Ok(patterns)
}
#[derive(Clone, serde::Serialize)]
pub struct ParsedPattern(pub bool, pub bool, pub bool, pub String);
static PATTERNS: LazyLock<Mutex<HashMap<String, ParsedPattern>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// [`parse_ignore_pattern`]'s fields, borrowed from `pattern`: parsing is a few
/// string checks, cheaper than the shared cache (whose lock every matching
/// thread would take for every pattern of every path).
fn parse_pattern_ref(pattern: &str) -> (bool, bool, bool, &str) {
    let negated = pattern.starts_with('!');
    let raw = pattern.strip_prefix('!').unwrap_or(pattern);
    (
        negated,
        raw.ends_with('/'),
        raw.trim_end_matches('/').contains('/'),
        raw.trim_matches('/'),
    )
}
pub fn parse_ignore_pattern(pattern: &str) -> ParsedPattern {
    let mut cache = PATTERNS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(got) = cache.get(pattern) {
        return got.clone();
    }
    let negated = pattern.starts_with('!');
    let raw = pattern.strip_prefix('!').unwrap_or(pattern);
    let value = ParsedPattern(
        negated,
        raw.ends_with('/'),
        raw.trim_end_matches('/').contains('/'),
        raw.trim_matches('/').into(),
    );
    if cache.len() >= 100000 {
        cache.clear();
    }
    cache.insert(pattern.into(), value.clone());
    value
}
pub fn lexical_relative(target: &Path, anchor: &Path) -> Option<String> {
    let target = path_syntax::posix_parts(&fsutil::path_string(target));
    let anchor = path_syntax::posix_parts(&fsutil::path_string(anchor));
    if target.len() < anchor.len()
        || !target
            .iter()
            .zip(&anchor)
            .all(|(a, b)| a == b || (cfg!(windows) && a.to_lowercase() == b.to_lowercase()))
    {
        return None;
    }
    Some(paths::nfc(&if target.len() == anchor.len() {
        ".".into()
    } else {
        target[anchor.len()..].join("/")
    }))
}
/// fnmatchcase-style wildcard matching. Unlike filesystem glob, '*' may cross '/'.
pub fn wildcard(text: &str, pattern: &str) -> bool {
    // `*` is the only variable-length token, so greedy matching that backtracks
    // to the last `*` decides the same language as the memoized recursion it
    // replaces (kept as `wildcard_reference` in the tests).
    let t: smallvec::SmallVec<[char; 64]> = text.chars().collect();
    let p: smallvec::SmallVec<[char; 32]> = pattern.chars().collect();
    let (mut i, mut j) = (0, 0);
    let mut resume: Option<(usize, usize)> = None;
    while i < t.len() {
        if j < p.len() {
            let step = match p[j] {
                '*' => {
                    resume = Some((j + 1, i));
                    j += 1;
                    continue;
                }
                '?' => Some(j + 1),
                '[' => class_step(&p, j, t[i]),
                c => (c == t[i]).then_some(j + 1),
            };
            if let Some(next) = step {
                i += 1;
                j = next;
                continue;
            }
        }
        match resume {
            Some((after, start)) => {
                j = after;
                i = start + 1;
                resume = Some((after, start + 1));
            }
            None => return false,
        }
    }
    p[j..].iter().all(|c| *c == '*')
}
/// The pattern index after a `[...]` class at `j` that matches `c`, or `None`.
/// An unclosed `[` is a literal bracket.
fn class_step(p: &[char], j: usize, c: char) -> Option<usize> {
    let mut end = j + 1;
    if p.get(end) == Some(&'!') {
        end += 1;
    }
    if p.get(end) == Some(&']') {
        end += 1;
    }
    while end < p.len() && p[end] != ']' {
        end += 1;
    }
    if end == p.len() {
        return (c == '[').then_some(j + 1);
    }
    let mut start = j + 1;
    let neg = p.get(start) == Some(&'!');
    if neg {
        start += 1;
    }
    let mut hit = false;
    let mut n = start;
    while n < end {
        if n + 2 < end && p[n + 1] == '-' {
            hit |= p[n] <= c && c <= p[n + 2];
            n += 3;
        } else {
            hit |= p[n] == c;
            n += 1;
        }
    }
    (hit != neg).then_some(end + 1)
}
#[cfg(test)]
fn wildcard_reference(text: &str, pattern: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    fn go(
        t: &[char],
        p: &[char],
        i: usize,
        j: usize,
        memo: &mut HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(v) = memo.get(&(i, j)) {
            return *v;
        }
        let value = if j == p.len() {
            i == t.len()
        } else {
            match p[j] {
                '*' => go(t, p, i, j + 1, memo) || (i < t.len() && go(t, p, i + 1, j, memo)),
                '?' => i < t.len() && go(t, p, i + 1, j + 1, memo),
                '[' => {
                    let mut end = j + 1;
                    if p.get(end) == Some(&'!') {
                        end += 1;
                    }
                    if p.get(end) == Some(&']') {
                        end += 1;
                    }
                    while end < p.len() && p[end] != ']' {
                        end += 1;
                    }
                    if end == p.len() {
                        i < t.len() && t[i] == '[' && go(t, p, i + 1, j + 1, memo)
                    } else if i == t.len() {
                        false
                    } else {
                        let mut start = j + 1;
                        let neg = p.get(start) == Some(&'!');
                        if neg {
                            start += 1;
                        }
                        let mut hit = false;
                        let mut n = start;
                        while n < end {
                            if n + 2 < end && p[n + 1] == '-' {
                                hit |= p[n] <= t[i] && t[i] <= p[n + 2];
                                n += 3;
                            } else {
                                hit |= p[n] == t[i];
                                n += 1;
                            }
                        }
                        (hit != neg) && go(t, p, i + 1, end + 1, memo)
                    }
                }
                c => i < t.len() && c == t[i] && go(t, p, i + 1, j + 1, memo),
            }
        };
        memo.insert((i, j), value);
        value
    }
    go(&text, &pattern, 0, 0, &mut HashMap::new())
}
fn match_globstar_slices<S: AsRef<str>>(
    path: &[S],
    pattern: &[S],
    mut i: usize,
    mut j: usize,
) -> bool {
    if i > path.len() || j > pattern.len() {
        return false;
    }
    let mut resume: Option<(usize, usize)> = None;
    while i < path.len() {
        if j < pattern.len() {
            let pat = pattern[j].as_ref();
            if pat == "**" {
                while j + 1 < pattern.len() && pattern[j + 1].as_ref() == "**" {
                    j += 1;
                }
                if j == pattern.len() - 1 {
                    return true;
                }
                resume = Some((j + 1, i));
                j += 1;
                continue;
            }
            if wildcard(path[i].as_ref(), pat) {
                i += 1;
                j += 1;
                continue;
            }
        }
        match resume {
            Some((after, start)) => {
                j = after;
                i = start + 1;
                resume = Some((after, start + 1));
            }
            None => return false,
        }
    }
    j == pattern.len()
}

#[allow(dead_code)]
pub fn match_globstar_parts(
    path: &[String],
    pattern: &[String],
    i: usize,
    j: usize,
    _memo: &mut HashMap<(usize, usize), bool>,
) -> bool {
    match_globstar_slices(path, pattern, i, j)
}

pub fn match_anchored_ignore_pattern(path: &str, pattern: &str) -> bool {
    let path: Vec<&str> = path.split('/').collect();
    let mut pat: Vec<&str> = Vec::new();
    let mut has_globstar = false;
    for seg in pattern.split('/') {
        if seg == "**" {
            has_globstar = true;
            if pat.last().copied() == Some("**") {
                continue;
            }
        }
        pat.push(seg);
    }
    if pat.len() > 1_000 {
        return false;
    }
    if !has_globstar {
        return path.len() == pat.len() && path.iter().zip(&pat).all(|(a, b)| wildcard(a, b));
    }
    match_globstar_slices(&path, &pat, 0, 0)
}
/// A pattern without a slash names one path component, so it is compared
/// with the target's own name only (0.9.85, #4242). Ancestors are tested one
/// by one by [`is_ignored`]'s parent walk; matching them here again let `*`
/// cross `/` and left a directory re-included with `!dir/` without its files.
fn unanchored_matches(name: &str, pattern: &str) -> bool {
    if cfg!(windows) {
        wildcard(&name.to_lowercase(), &pattern.to_lowercase())
    } else {
        wildcard(name, pattern)
    }
}
fn evaluate(target: &Path, patterns: &Patterns, cache: &mut MatchCache) -> bool {
    if let Some(v) = cache.get(target) {
        return *v;
    }
    let mut result = false;
    let mut per_anchor: HashMap<&Path, Option<String>> = HashMap::new();
    let mut target_dir = None;
    // Per-target values the pattern loop would otherwise recompute per pattern.
    let name = paths::nfc(&target.file_name().unwrap_or_default().to_string_lossy());
    for (anchor, pattern) in patterns {
        // A pattern only applies below its anchor. Most anchors of a large
        // tree (one per ignore file) are not ancestors of the target: skip
        // them before any string work. `Path::starts_with` compares whole
        // components like `lexical_relative`, which decides the rest.
        if !cfg!(windows)
            && target.is_absolute()
            && anchor.is_absolute()
            && !target.starts_with(anchor)
        {
            continue;
        }
        let rel = per_anchor
            .entry(anchor)
            .or_insert_with(|| lexical_relative(target, anchor));
        let Some(rel) = rel else {
            continue;
        };
        if rel == "." {
            continue;
        }
        let (negated, directory_only, path_relative, p) = parse_pattern_ref(pattern);
        if p.is_empty() {
            continue;
        }
        let mut matched = if path_relative {
            match_anchored_ignore_pattern(rel, p)
        } else {
            unanchored_matches(&name, p)
        };
        if matched && directory_only {
            matched = *target_dir.get_or_insert_with(|| target.is_dir());
        }
        if matched {
            result = !negated;
        }
    }
    cache.insert(target.to_path_buf(), result);
    result
}
pub fn is_ignored(path: &Path, root: &Path, patterns: &Patterns, cache: &mut MatchCache) -> bool {
    if patterns.is_empty() {
        return false;
    }
    if let Ok(relative) = path.strip_prefix(root) {
        let parts = relative.components().collect::<Vec<_>>();
        let mut ancestor = root.to_path_buf();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            ancestor.push(part.as_os_str());
            if evaluate(&ancestor, patterns, cache) {
                return true;
            }
        }
    }
    evaluate(path, patterns, cache)
}
pub struct IgnoreState {
    pub root: PathBuf,
    pub patterns: Patterns,
    pub explicit: Patterns,
    pub tracked_files: HashSet<String>,
    pub tracked_dirs: HashSet<String>,
    pub cache: MatchCache,
    pub explicit_cache: MatchCache,
    pub loaded: HashSet<PathBuf>,
    pub gitignore: bool,
    /// Directories under the root that are linked worktrees of a checkout
    /// inside the root (Graphify 0.9.101, #4912), memoised per directory.
    pub linked_boundaries: HashMap<PathBuf, bool>,
}
impl IgnoreState {
    pub fn new(
        root: &Path,
        extra: &[String],
        gitignore: bool,
        warnings: &mut EncodingWarnings,
    ) -> Result<Self> {
        let root = fsutil::resolve_missing(root).map_err(crate::Error::from)?;
        let mut patterns = load_ignore_file(&root, gitignore, warnings)?;
        let mut explicit = load_ignore_file(&root, false, warnings)?;
        let (tracked_files, tracked_dirs) = if gitignore && patterns.len() > explicit.len() {
            git_tracked_path_keys(&root)
        } else {
            (HashSet::new(), HashSet::new())
        };
        for raw in extra {
            let line = parse_gitignore_line(raw);
            if !line.is_empty() {
                patterns.push((root.clone(), line.clone()));
                explicit.push((root.clone(), line));
            }
        }
        Ok(Self {
            loaded: HashSet::from([root.clone()]),
            root,
            patterns,
            explicit,
            tracked_files,
            tracked_dirs,
            cache: HashMap::new(),
            explicit_cache: HashMap::new(),
            gitignore,
            linked_boundaries: HashMap::new(),
        })
    }
    pub fn load_directory(&mut self, path: &Path, warnings: &mut EncodingWarnings) -> Result<()> {
        if self.loaded.insert(path.into()) {
            self.patterns
                .extend(load_dir_own_ignore(path, self.gitignore, warnings)?);
            self.explicit
                .extend(load_dir_own_ignore(path, false, warnings)?);
        }
        Ok(())
    }
    pub fn is_scan_ignored(&mut self, path: &Path) -> bool {
        if !is_ignored(path, &self.root, &self.patterns, &mut self.cache) {
            return false;
        }
        if is_ignored(path, &self.root, &self.explicit, &mut self.explicit_cache) {
            return true;
        }
        let key = path_identity(path);
        !self.tracked_files.contains(&key) && !self.tracked_dirs.contains(&key)
    }
    /// [`Self::is_scan_ignored`] with caller-owned match caches (pattern and
    /// explicit-pattern memo), so threads can share the rules: the caches
    /// only memoise the match, never change it.
    pub fn is_scan_ignored_with(&self, path: &Path, caches: &mut (MatchCache, MatchCache)) -> bool {
        if !is_ignored(path, &self.root, &self.patterns, &mut caches.0) {
            return false;
        }
        if is_ignored(path, &self.root, &self.explicit, &mut caches.1) {
            return true;
        }
        let key = path_identity(path);
        !self.tracked_files.contains(&key) && !self.tracked_dirs.contains(&key)
    }
    pub fn predicate(&mut self, path: &Path, warnings: &mut EncodingWarnings) -> Result<bool> {
        let path = absolute_lexical(path);
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return Ok(false);
        };
        let parts = rel.components().collect::<Vec<_>>();
        if detect_types::contains_ignore_ascii_case(
            "_SKIP_FILES",
            &path.file_name().unwrap_or_default().to_string_lossy(),
        ) || detect_types::is_installed_rule_file(&path)
        {
            return Ok(true);
        }
        let mut parent = self.root.clone();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if detect_types::is_noise_dir(&part.as_os_str().to_string_lossy(), Some(&parent)) {
                return Ok(true);
            }
            parent.push(part.as_os_str());
            // A linked worktree of a checkout under the root is excluded as
            // the scan excludes it, so reconcile evicts its old records
            // (Graphify 0.9.101, #4912).
            let linked = match self.linked_boundaries.get(&parent) {
                Some(&linked) => linked,
                None => {
                    let linked = linked_worktree_main_root(&parent)
                        .is_some_and(|main| resolves_under_root(&main, &self.root));
                    self.linked_boundaries.insert(parent.clone(), linked);
                    linked
                }
            };
            if linked {
                return Ok(true);
            }
        }
        let mut ancestor = self.root.clone();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            ancestor.push(part.as_os_str());
            self.load_directory(&ancestor, warnings)?;
        }
        Ok(self.is_scan_ignored(&path))
    }
}
pub fn auto_follow_symlinks(root: &Path) -> bool {
    fs::read_dir(root).is_ok_and(|entries| entries.flatten().any(|e| e.path().is_symlink()))
}
/// `_linked_worktree_main_root` (Graphify 0.9.97, #4683): the main
/// checkout's root for a linked worktree folder, else `None`. `git worktree
/// add` gives the linked checkout a `.git` file reading `gitdir:
/// <main>/.git/worktrees/<name>`, whose `commondir` points back at the shared
/// `<main>/.git`. A submodule's gitdir has no `commondir`, a bare repository's
/// shared folder is not named `.git`, and a moved main checkout leaves it
/// dangling: all three give `None`. No git process is run.
pub fn linked_worktree_main_root(directory: &Path) -> Option<PathBuf> {
    let dot_git = directory.join(".git");
    if fsutil::link_points_remote(&dot_git) || !dot_git.is_file() {
        return None;
    }
    // Both values are read as git reads them, not trimmed: a value git would
    // read differently names no main checkout.
    let mut gd = PathBuf::from(gitdir_value(&dot_git)?);
    // Never look under a UNC gitdir or commondir (GHSA-g6c9-j4vm-mwq4),
    // unless it stays on the share the checkout itself is on.
    let home = fsutil::share_home(directory);
    if fsutil::leaves_share(home.as_deref(), &gd) {
        return None;
    }
    // Resolved whether absolute or not, so a link on the way is checked.
    gd = fsutil::resolve_missing(&directory.join(gd)).ok()?;
    let raw = fsutil::read_local(&gd.join("commondir")).ok()?;
    let raw = String::from_utf8(raw).ok()?;
    let mut cd = PathBuf::from(pointer_value(&raw)?);
    if fsutil::leaves_share(home.as_deref(), &cd) {
        return None;
    }
    cd = fsutil::resolve_missing(&gd.join(cd)).ok()?;
    if cd.file_name()? != ".git" || !cd.is_dir() {
        return None;
    }
    cd.parent().map(Path::to_path_buf)
}
pub fn resolves_under_root(path: &Path, root: &Path) -> bool {
    match (fsutil::resolve_missing(path), fsutil::resolve_missing(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}
/// [`resolves_under_root`] with the root already resolved (`None`: it could
/// not be) and each directory resolved once through `dirs`. Resolving a
/// directory and then a name from it walks the same components as resolving
/// the whole path, one `lstat` per component.
pub fn resolves_under_resolved_root(
    path: &Path,
    root: Option<&Path>,
    dirs: &mut HashMap<PathBuf, PathBuf>,
) -> bool {
    let Some(root) = root else {
        return false;
    };
    let resolved = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if path.is_absolute() => {
            let dir = match dirs.get(parent) {
                Some(dir) => Ok(dir.clone()),
                None => fsutil::resolve_missing(parent).inspect(|dir| {
                    dirs.insert(parent.to_path_buf(), dir.clone());
                }),
            };
            dir.and_then(|dir| fsutil::resolve_missing_from(&dir, Path::new(name)))
        }
        _ => fsutil::resolve_missing(path),
    };
    resolved.is_ok_and(|p| p.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn siblings_reuse_ancestor_cache_entries() {
        let root = Path::new("/repo");
        let patterns = vec![(root.into(), "*.tmp".into())];
        let mut cache = MatchCache::new();
        for name in ["a/b/first.py", "a/b/second.py", "a/c/third.py"] {
            assert!(!is_ignored(&root.join(name), root, &patterns, &mut cache));
        }
        assert_eq!(cache.len(), 6);
        let original = cache.clone();
        assert!(!is_ignored(
            &root.join("a/b/first.py"),
            root,
            &patterns,
            &mut cache
        ));
        assert_eq!(cache, original);
    }

    /// A `.git` file whose `gitdir:` or `commondir` names a UNC path is
    /// never followed, and git is not run beside it (Graphify 0.9.105,
    /// GHSA-g6c9-j4vm-mwq4). On Unix `//x` is the local path `/x`, so a real
    /// folder reached that way shows the check comes before any look.
    #[test]
    fn a_unc_gitdir_or_commondir_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let text = |path: &Path| fsutil::path_string(path);
        let main = tmp.join("main");
        fs::create_dir_all(main.join(".git/info")).unwrap();
        fs::write(main.join(".git/info/exclude"), "*.tmp\n").unwrap();
        let worktree = main.join(".git/worktrees/w");
        fs::create_dir_all(&worktree).unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        let dot_git = checkout.join(".git");

        // A linked worktree: gitdir, then commondir back to the main .git.
        fs::write(&dot_git, format!("gitdir: {}\n", text(&worktree))).unwrap();
        fs::write(worktree.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            git_info_exclude(&checkout),
            Some(main.join(".git/info/exclude"))
        );
        assert_eq!(linked_worktree_main_root(&checkout), Some(main.clone()));
        assert!(git_dir_is_local(&checkout));
        assert!(git_dir_is_local(&checkout.join("sub/folder")));

        // A UNC commondir.
        #[cfg(unix)]
        {
            let unc = format!("/{}\n", text(&main.join(".git")));
            fs::write(worktree.join("commondir"), unc).unwrap();
            assert_eq!(git_info_exclude(&checkout), None);
            assert_eq!(linked_worktree_main_root(&checkout), None);
            assert!(!git_dir_is_local(&checkout));
            assert!(!git_dir_is_local(&checkout.join("sub/folder")));
            fs::write(worktree.join("commondir"), "../..\n").unwrap();
        }

        // A UNC gitdir, in both spellings.
        let unc = [r"\\graphicle-test.invalid\share\w".to_string()]
            .into_iter()
            .chain(cfg!(unix).then(|| format!("/{}", text(&worktree))));
        for gitdir in unc {
            fs::write(&dot_git, format!("gitdir: {gitdir}\n")).unwrap();
            assert_eq!(git_info_exclude(&checkout), None, "{gitdir}");
            assert_eq!(linked_worktree_main_root(&checkout), None, "{gitdir}");
            assert!(!git_dir_is_local(&checkout), "{gitdir}");
            let (files, dirs) = git_tracked_path_keys(&checkout);
            assert!(files.is_empty() && dirs.is_empty(), "{gitdir}");
        }

        // A `.git` folder whose config or pointers lead git elsewhere.
        let plain = tmp.join("plain");
        let git = plain.join(".git");
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("config"), "[core]\n\tbare = false\n").unwrap();
        assert!(git_dir_is_local(&plain));
        for (file, text) in [
            ("config", "[include]\n\tpath = local.inc\n"),
            ("config", "[includeIf \"gitdir:x\"]\n\tpath = y\n"),
            (
                "config",
                "[core]\n\texcludesFile = //graphicle-test.invalid/s/x\n",
            ),
            (
                "config",
                "[core]\n\texcludesFile = \"\\\\\\\\graphicle-test.invalid\\\\s\"\n",
            ),
            (
                "config",
                "[core]\n\tworktree = /\"/\"graphicle-test.invalid/s\n",
            ),
            (
                "config",
                "[core]\n\texcludesFile = \\\n//graphicle-test.invalid/s/x\n",
            ),
            ("config", "\u{feff}[include]\n\tpath = local.inc\n"),
            (
                "config",
                "[core]\n\texcludesFile = :(optional)//graphicle-test.invalid/s/x\n",
            ),
            (
                "config",
                "[core]\n\texcludesFile = %(prefix)///graphicle-test.invalid/s/x\n",
            ),
            (
                "config",
                "[core]\n\tworktree = :(optional)%(prefix)///graphicle-test.invalid/s\n",
            ),
            (
                "objects/info/alternates",
                "\"\\134\\134graphicle-test.invalid\\134s\"\n",
            ),
            ("commondir", "//graphicle-test.invalid/s\n"),
            (
                "objects/info/alternates",
                "//graphicle-test.invalid/s/objects\n",
            ),
            ("objects/info/alternates", "../../alt\0x\n"),
        ] {
            fs::write(git.join(file), text).unwrap();
            assert!(!git_dir_is_local(&plain), "{file}: {text}");
            assert!(!git_dir_is_local(&plain.join("sub")), "{file}: {text}");
            fs::remove_file(git.join(file)).unwrap();
            if file == "config" {
                fs::write(git.join("config"), "[core]\n\tbare = false\n").unwrap();
            }
        }
        assert!(git_dir_is_local(&plain));

        // A shipped config that names a command git could run.
        for text in [
            "[filter \"x\"]\n\tclean = cmd /c dir \\\\h\\s\n",
            "[filter \"x\"]\n\tprocess = sh -c true\n",
            "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f && x\n",
        ] {
            fs::write(git.join("config"), text).unwrap();
            assert!(!git_dir_is_local(&plain), "{text}");
        }
        let lfs = "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f\n\tprocess = git-lfs filter-process\n\trequired = true\n";
        fs::write(git.join("config"), lfs).unwrap();
        assert!(git_dir_is_local(&plain));
        fs::write(git.join("config"), "[core]\n\tbare = false\n").unwrap();
    }

    /// Alternates are taken relative to `objects`, as git takes them, and the
    /// alternates of an alternate are checked too; a tracked link to another
    /// machine is not followed when git lists the tracked files.
    #[test]
    fn chained_alternates_and_tracked_links_stay_local() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let plain = tmp.join("plain");
        let git = plain.join(".git");
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(plain.join("alt1/info")).unwrap();
        fs::write(git.join("objects/info/alternates"), "# note\n../../alt1\n").unwrap();
        assert!(git_dir_is_local(&plain));
        fs::write(
            plain.join("alt1/info/alternates"),
            "//graphicle-test.invalid/s/objects\n",
        )
        .unwrap();
        assert!(!git_dir_is_local(&plain));
        fs::remove_file(plain.join("alt1/info/alternates")).unwrap();
        #[cfg(unix)]
        {
            fs::remove_dir_all(plain.join("alt1")).unwrap();
            std::os::unix::fs::symlink(format!("/{}", tmp.display()), plain.join("alt1")).unwrap();
            assert!(!git_dir_is_local(&plain));
            fs::remove_file(plain.join("alt1")).unwrap();
        }
        fs::remove_file(git.join("objects/info/alternates")).unwrap();

        #[cfg(unix)]
        {
            let repo = tmp.join("repo");
            fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let ok = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                    .args(["-c", "commit.gpgsign=false"])
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success();
                assert!(ok, "git {args:?}");
            };
            git(&["init", "-q"]);
            fs::write(repo.join("plain.txt"), "x").unwrap();
            fs::write(tmp.join("target.txt"), "x").unwrap();
            std::os::unix::fs::symlink(
                format!("/{}", tmp.join("target.txt").display()),
                repo.join("leak"),
            )
            .unwrap();
            git(&["add", "plain.txt", "leak"]);
            git(&["commit", "-qm", "x"]);
            let (files, _) = git_tracked_path_keys(&repo);
            assert!(files.contains(&path_identity(&repo.join("plain.txt"))));
            assert!(!files.contains(&path_identity(&repo.join("leak"))));
        }
    }

    /// Review round 4: a pointer with stray spaces is refused, an alternates
    /// file that repeats a folder is walked once, and a `HEAD` link outside
    /// `refs/` does not stop the climb.
    #[test]
    fn pointer_spacing_alternate_fan_out_and_head_links() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(checkout.join(" .g")).unwrap();
        fs::write(checkout.join(".git"), "gitdir:  .g\n").unwrap();
        assert!(!git_dir_is_local(&checkout));
        fs::write(checkout.join(".git"), "gitdir: .g \n").unwrap();
        assert!(!git_dir_is_local(&checkout));

        let plain = tmp.join("plain");
        let git = plain.join(".git");
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("objects/info/alternates"), ".\n".repeat(20)).unwrap();
        let started = std::time::Instant::now();
        assert!(git_dir_is_local(&plain));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        fs::write(git.join("objects/info/alternates"), " .\n").unwrap();
        assert!(!git_dir_is_local(&plain));
        fs::remove_file(git.join("objects/info/alternates")).unwrap();

        #[cfg(unix)]
        {
            let sub = plain.join("sub");
            fs::create_dir_all(sub.join(".git/objects")).unwrap();
            fs::create_dir_all(sub.join(".git/refs")).unwrap();
            fs::write(sub.join("head.txt"), "ref: refs/heads/main\n").unwrap();
            std::os::unix::fs::symlink(sub.join("head.txt"), sub.join(".git/HEAD")).unwrap();
            fs::write(git.join("config"), "[include]\n\tpath = x\n").unwrap();
            assert!(!git_dir_is_local(&sub));
            fs::remove_file(git.join("config")).unwrap();
            assert!(git_dir_is_local(&sub));
        }
    }

    /// git passes over a `.git` folder that is not a repository and climbs
    /// on, so the check must climb too: a parent whose `.git` file points to
    /// another machine stops git there.
    #[test]
    fn a_folder_that_is_not_a_repository_does_not_stop_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let sub = tmp.join("p/sub");
        fs::create_dir_all(sub.join(".git")).unwrap();
        fs::write(
            tmp.join("p/.git"),
            "gitdir: \\\\graphicle-test.invalid\\share\\g\n",
        )
        .unwrap();
        assert!(!git_dir_is_local(&sub));
        // git ends a `.git` file's value at a NUL byte, so names another
        // folder than the one the check would read.
        let nul = tmp.join("nul-byte");
        fs::create_dir_all(nul.join(".g/objects")).unwrap();
        fs::create_dir_all(nul.join(".g/refs")).unwrap();
        fs::write(nul.join(".g/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(nul.join(".git"), "gitdir: .g\n").unwrap();
        assert!(git_dir_is_local(&nul));
        fs::write(nul.join(".git"), "gitdir: .g\0x\n").unwrap();
        assert!(!git_dir_is_local(&nul));
        assert_eq!(pointer_value(".g\0x\n"), None);
        assert_eq!(pointer_value(".g\n"), Some(".g"));
        // A real repository below stops the climb, as it stops git.
        for part in ["objects", "refs"] {
            fs::create_dir_all(sub.join(".git").join(part)).unwrap();
        }
        fs::write(sub.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(git_dir_is_local(&sub));
        // git does not take an object name followed by a space or `\r`, and
        // climbs on.
        for head in [
            "0000000000000000000000000000000000000000 \n",
            "0000000000000000000000000000000000000000\r\n",
        ] {
            fs::write(sub.join(".git/HEAD"), head).unwrap();
            assert!(!git_dir_is_local(&sub), "{head:?}");
        }
        fs::write(
            sub.join(".git/HEAD"),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        assert!(git_dir_is_local(&sub));
    }

    /// A link to another machine among the parts git opens first, in the
    /// git directory or in the common directory it names, is refused, not
    /// climbed past.
    #[cfg(unix)]
    #[test]
    fn links_inside_the_git_directory_and_common_directory_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        let remote = format!("/{}", away.display());
        for part in ["HEAD", "refs", "objects", "index", "packed-refs"] {
            let repo = tmp.join(format!("direct-{part}"));
            let git = repo.join(".git");
            fs::create_dir_all(&git).unwrap();
            for made in ["objects", "refs"] {
                if made != part {
                    fs::create_dir_all(git.join(made)).unwrap();
                }
            }
            if part != "HEAD" {
                fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            }
            std::os::unix::fs::symlink(&remote, git.join(part)).unwrap();
            assert!(!git_dir_is_local(&repo), "{part}");
        }
        for part in ["refs", "objects"] {
            let repo = tmp.join(format!("common-{part}"));
            let git = repo.join(".git");
            for made in ["objects", "refs", "common"] {
                fs::create_dir_all(git.join(made)).unwrap();
            }
            fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            fs::write(git.join("commondir"), "common\n").unwrap();
            let other = if part == "refs" { "objects" } else { "refs" };
            fs::create_dir_all(git.join("common").join(other)).unwrap();
            std::os::unix::fs::symlink(&remote, git.join("common").join(part)).unwrap();
            assert!(!git_dir_is_local(&repo), "common {part}");
        }
        // The same through a `.git` file.
        let repo = tmp.join("file");
        fs::create_dir_all(repo.join(".g/objects")).unwrap();
        fs::write(repo.join(".git"), "gitdir: .g\n").unwrap();
        std::os::unix::fs::symlink(&remote, repo.join(".g/HEAD")).unwrap();
        assert!(!git_dir_is_local(&repo));

        // A folder reached through a local link is checked where the link
        // leads as well as where it is.
        let hostile = tmp.join("hostile");
        fs::create_dir_all(hostile.join("sub")).unwrap();
        fs::write(
            hostile.join(".git"),
            "gitdir: \\\\graphicle-test.invalid\\share\\g\n",
        )
        .unwrap();
        let clean = tmp.join("clean");
        fs::create_dir_all(&clean).unwrap();
        std::os::unix::fs::symlink(hostile.join("sub"), clean.join("link")).unwrap();
        assert!(!git_dir_is_local(&clean.join("link")));
        // And the other way: a link under the hostile folder into a clean
        // one (git on Windows climbs the folders as spelled).
        fs::create_dir_all(clean.join("sub")).unwrap();
        assert!(git_dir_is_local(&clean.join("sub")));
        std::os::unix::fs::symlink(clean.join("sub"), hostile.join("link")).unwrap();
        assert!(!git_dir_is_local(&hostile.join("link")));
    }

    /// The folder git's config check runs from is told apart from a link or
    /// a folder made later under the same name, so it is made again under a
    /// new name rather than reused.
    #[test]
    fn the_probe_folder_is_told_apart_from_a_replacement() {
        let probe = git_probe_folder().unwrap();
        assert!(probe.is_dir());
        assert_eq!(git_probe_folder().unwrap(), probe);
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let folder = tmp.join("f");
        fs::create_dir(&folder).unwrap();
        let made = folder_identity(&folder).unwrap();
        #[cfg(unix)]
        {
            // The first folder still exists elsewhere, so the new one is
            // another inode.
            let old = tmp.join("old");
            fs::rename(&folder, &old).unwrap();
            fs::create_dir(&folder).unwrap();
            assert_ne!(folder_identity(&folder), Some(made));
            fs::remove_dir(&folder).unwrap();
            std::os::unix::fs::symlink(&old, &folder).unwrap();
            assert_eq!(folder_identity(&folder), None);
        }
        let _ = made;
    }

    /// A `.git` folder git takes for a repository, made by hand.
    fn bare_git_folder(git: &Path) {
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// actions/checkout v6 and later keep the token in a file outside the
    /// checkout and name it, for the runner and for a container, in
    /// `includeIf.gitdir:` entries: such a checkout keeps git. Any other
    /// include is refused, and the file is held to the config's own rules.
    #[test]
    fn a_checkout_of_github_actions_keeps_git() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let text = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let repo = tmp.join("w/repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let temp = tmp.join("_temp");
        fs::create_dir_all(&temp).unwrap();
        let file = temp.join("git-credentials-6f0d7b0e-0001.config");
        let gitdir = text(&git);
        let config = |entries: &[(&str, &str)]| {
            let mut out = "[core]\n\tbare = false\n".to_string();
            for (section, path) in entries {
                out += &format!("[{section}]\n\tpath = {path}\n");
            }
            fs::write(git.join("config"), out).unwrap();
        };
        let here = format!("includeIf \"gitdir:{gitdir}\"");
        let worktrees = format!("includeIf \"gitdir:{gitdir}/worktrees/*\"");
        let (here, named) = (here.as_str(), text(&file));
        let entries = [
            (here, named.as_str()),
            (worktrees.as_str(), named.as_str()),
            (
                "includeIf \"gitdir:/github/workspace/.git\"",
                "/github/runner_temp/git-credentials-6f0d7b0e-0001.config",
            ),
        ];
        let token = "[http \"https://github.com/\"]\n\textraheader = AUTHORIZATION: basic eA==\n";
        config(&entries);
        // Before the file is written and after it is removed, and with it.
        assert!(git_dir_is_local(&repo));
        fs::write(&file, token).unwrap();
        assert!(git_dir_is_local(&repo));
        assert!(git_dir_is_local(&repo.join("sub")));

        for refused in [
            "[include]\n\tpath = more.config\n",
            "[filter \"x\"]\n\tclean = sh -c true\n",
            "[core]\n\texcludesFile = //graphicle-test.invalid/s/x\n",
        ] {
            fs::write(&file, format!("{token}{refused}")).unwrap();
            assert!(!git_dir_is_local(&repo), "{refused}");
        }
        // It may not name a second one, nor be a folder.
        fs::write(
            &file,
            format!("{token}[{here}]\n\tpath = {}\n", text(&file)),
        )
        .unwrap();
        assert!(!git_dir_is_local(&repo));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(!git_dir_is_local(&repo));
        fs::remove_dir(&file).unwrap();
        fs::write(&file, token).unwrap();
        assert!(git_dir_is_local(&repo));

        let other = text(&temp.join("other.config"));
        let climbs = format!("{}/../_temp/git-credentials-1.config", text(&temp));
        for (section, path) in [
            ("include", named.as_str()),
            ("includeIf \"onbranch:main\"", named.as_str()),
            (here, other.as_str()),
            (here, climbs.as_str()),
            (here, "git-credentials-1.config"),
            (here, "~/git-credentials-1.config"),
            (here, "//graphicle-test.invalid/s/git-credentials-1.config"),
        ] {
            config(&[(section, path)]);
            assert!(!git_dir_is_local(&repo), "{section}: {path}");
        }
        #[cfg(unix)]
        {
            let linked = temp.join("git-credentials-2.config");
            std::os::unix::fs::symlink("//graphicle-test.invalid/s/x", &linked).unwrap();
            let linked = text(&linked);
            config(&[(here, linked.as_str())]);
            assert!(!git_dir_is_local(&repo));
        }
    }

    /// A link to another machine anywhere in the git directory or the
    /// common directory (refs, packs, loose objects, `info/*`, `shallow`,
    /// `sharedindex.*`, logs, hooks), directly or behind a local link to a
    /// folder, is refused; a local link is walked where it leads, and the
    /// walk is bounded in depth. On Unix `//x` is the local path `/x`, so
    /// the targets exist, and only the check keeps them from being followed.
    #[cfg(unix)]
    #[test]
    fn links_deep_inside_git_folders_are_refused() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        fs::write(away.join("f"), "x").unwrap();
        let remote = format!("/{}", away.display());
        let remote_file = format!("/{}", away.join("f").display());
        for (n, part) in [
            "refs/heads/main",
            "refs/tags",
            "objects/pack",
            "objects/info/packs",
            "objects/ab/cdef0123456789abcdef0123456789abcdef01",
            "info/exclude",
            "shallow",
            "sharedindex.0123456789abcdef0123456789abcdef01234567",
            "logs/HEAD",
            "hooks/post-commit",
            "rebase-merge/head-name",
        ]
        .iter()
        .enumerate()
        {
            let repo = tmp.join(format!("deep-{n}"));
            let git = repo.join(".git");
            bare_git_folder(&git);
            let link = git.join(part);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            assert!(git_dir_is_local(&repo), "{part}: before");
            symlink(&remote_file, &link).unwrap();
            assert!(!git_dir_is_local(&repo), "{part}");
            assert!(!git_dir_is_local(&repo.join("sub")), "{part}");
        }
        // Behind a local link to a folder.
        let repo = tmp.join("behind");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let elsewhere = tmp.join("elsewhere-refs");
        fs::create_dir_all(elsewhere.join("heads")).unwrap();
        fs::remove_dir_all(git.join("refs")).unwrap();
        symlink(&elsewhere, git.join("refs")).unwrap();
        assert!(git_dir_is_local(&repo));
        symlink(&remote, elsewhere.join("heads/main")).unwrap();
        assert!(!git_dir_is_local(&repo));
        // In the common directory of a linked worktree.
        let main = tmp.join("main");
        bare_git_folder(&main.join(".git"));
        let worktree = main.join(".git/worktrees/w");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join("HEAD"), "ref: refs/heads/w\n").unwrap();
        fs::write(worktree.join("commondir"), "../..\n").unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(
            checkout.join(".git"),
            format!("gitdir: {}\n", worktree.display()),
        )
        .unwrap();
        assert!(git_dir_is_local(&checkout));
        symlink(&remote_file, main.join(".git/refs/heads/w")).unwrap();
        assert!(!git_dir_is_local(&checkout));
        // A walk deeper than its bound is refused rather than finished.
        let repo = tmp.join("depth");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let mut deep = git.join("refs/heads");
        for i in 0..12 {
            deep.push(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        assert!(git_dir_is_local(&repo));
        for i in 12..GIT_TREE_DEPTH + 4 {
            deep.push(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        assert!(!git_dir_is_local(&repo));
    }

    /// git reads the alternates file of an alternate five levels down, then
    /// ignores its lines: that file is checked too, and every alternate
    /// folder is walked for links. A NUL byte after a comment is refused, as
    /// git's reading stops there.
    #[cfg(unix)]
    #[test]
    fn the_last_alternates_file_git_reads_is_checked() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        fs::write(away.join("a"), "\n").unwrap();
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let mut previous = git.join("objects");
        for i in 1..=6 {
            let alt = tmp.join(format!("alt{i}"));
            fs::create_dir_all(alt.join("info")).unwrap();
            fs::write(
                previous.join("info/alternates"),
                format!("{}\n", alt.display()),
            )
            .unwrap();
            previous = alt;
        }
        assert!(git_dir_is_local(&repo));
        // Lines at that depth are ignored by git, and here.
        fs::write(
            tmp.join("alt6/info/alternates"),
            "//graphicle-test.invalid/s/objects\n",
        )
        .unwrap();
        assert!(git_dir_is_local(&repo));
        fs::remove_file(tmp.join("alt6/info/alternates")).unwrap();
        // The file itself is read.
        symlink(
            format!("/{}", away.join("a").display()),
            tmp.join("alt6/info/alternates"),
        )
        .unwrap();
        assert!(!git_dir_is_local(&repo));
        fs::remove_file(tmp.join("alt6/info/alternates")).unwrap();
        // A link inside an alternate folder.
        fs::create_dir_all(tmp.join("alt3/pack")).unwrap();
        assert!(git_dir_is_local(&repo));
        symlink(
            format!("/{}", away.join("a").display()),
            tmp.join("alt3/pack/x.pack"),
        )
        .unwrap();
        assert!(!git_dir_is_local(&repo));
        fs::remove_file(tmp.join("alt3/pack/x.pack")).unwrap();
        // A folder reached first five levels down is checked again when it
        // is reached nearer.
        fs::write(
            git.join("objects/info/alternates"),
            format!(
                "{}\n{}\n",
                tmp.join("alt1").display(),
                tmp.join("alt6").display()
            ),
        )
        .unwrap();
        fs::write(
            tmp.join("alt6/info/alternates"),
            "//graphicle-test.invalid/s/objects\n",
        )
        .unwrap();
        assert!(!git_dir_is_local(&repo));
        // NUL after a comment line.
        let plain = tmp.join("plain");
        bare_git_folder(&plain.join(".git"));
        fs::create_dir_all(plain.join("alt1/info")).unwrap();
        fs::write(
            plain.join(".git/objects/info/alternates"),
            "# note\n../../alt1\n",
        )
        .unwrap();
        assert!(git_dir_is_local(&plain));
        fs::write(
            plain.join(".git/objects/info/alternates"),
            "# note\0\n../../alt1\n",
        )
        .unwrap();
        assert!(!git_dir_is_local(&plain));
    }

    /// `core.worktree` (relative to the git folder) and `core.excludesFile`,
    /// `core.attributesFile` and `core.hooksPath` (relative to the work
    /// tree) that lead to another machine through a link in the repository
    /// are refused; values under the user's home or plain local files are
    /// not.
    #[cfg(unix)]
    #[test]
    fn config_paths_through_a_link_to_another_machine_are_refused() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        fs::write(away.join("x"), "*.tmp\n").unwrap();
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        symlink(format!("/{}", away.display()), repo.join("linked")).unwrap();
        fs::write(repo.join("plain-excludes"), "*.tmp\n").unwrap();
        let config = |text: &str| fs::write(git.join("config"), text).unwrap();
        for text in [
            "[core]\n\tworktree = ../linked\n",
            "[core]\n\texcludesFile = linked/x\n",
            "[core]\n\tattributesFile = linked/x\n",
            "[core]\n\thooksPath = linked\n",
            "[core]\n\texcludesFile = :(optional)linked/x\n",
        ] {
            config(text);
            assert!(!git_dir_is_local(&repo), "{text}");
        }
        for text in [
            "[core]\n\texcludesFile = plain-excludes\n",
            "[core]\n\texcludesFile = ~/graphicle-test-excludes\n",
            "[core]\n\thooksPath = .husky\n",
        ] {
            config(text);
            assert!(git_dir_is_local(&repo), "{text}");
        }
        // Through the work tree `core.worktree` names.
        fs::create_dir_all(repo.join("tree")).unwrap();
        symlink(format!("/{}", away.display()), repo.join("tree/other")).unwrap();
        config("[core]\n\tworktree = ../tree\n\texcludesFile = plain-excludes\n");
        assert!(git_dir_is_local(&repo));
        config("[core]\n\tworktree = ../tree\n\texcludesFile = other/x\n");
        assert!(!git_dir_is_local(&repo));
        assert!(ceiling_value(Path::new("/tmp/plain")).is_some());
        let split = if cfg!(windows) { "/a;b" } else { "/a:b" };
        assert!(ceiling_value(Path::new(split)).is_none());
    }

    /// A `gitdir:` or `commondir` value with `..` names one folder when
    /// links are followed first and another when `..` is applied to the
    /// text, as Windows applies it: a link to another machine in either is
    /// refused.
    #[cfg(unix)]
    #[test]
    fn both_readings_of_a_pointer_with_dot_dot_are_checked() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        bare_git_folder(&away);
        // Followed first, `lnk/..` is `elsewhere`, which holds a real git
        // folder `g`; read as text it is the checkout, where `g` leads away.
        let elsewhere = tmp.join("elsewhere");
        bare_git_folder(&elsewhere.join("g"));
        fs::create_dir_all(elsewhere.join("x")).unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        symlink(elsewhere.join("x"), checkout.join("lnk")).unwrap();
        fs::write(checkout.join(".git"), "gitdir: lnk/../g\n").unwrap();
        bare_git_folder(&checkout.join("g"));
        assert!(git_dir_is_local(&checkout));
        fs::remove_dir_all(checkout.join("g")).unwrap();
        symlink(format!("/{}", away.display()), checkout.join("g")).unwrap();
        assert!(!git_dir_is_local(&checkout));
        // The same for `commondir`.
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        symlink(elsewhere.join("x"), git.join("lnk")).unwrap();
        fs::write(git.join("commondir"), "lnk/../c\n").unwrap();
        bare_git_folder(&elsewhere.join("c"));
        bare_git_folder(&git.join("c"));
        assert!(git_dir_is_local(&repo));
        fs::remove_dir_all(git.join("c")).unwrap();
        symlink(format!("/{}", away.display()), git.join("c")).unwrap();
        assert!(!git_dir_is_local(&repo));
    }

    /// `linked_worktree_main_root` and `git_info_exclude` read `gitdir:` and
    /// `commondir` as git does: a value with stray spaces names no main
    /// checkout and no exclude file.
    #[test]
    fn worktree_pointers_are_read_as_git_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let main = tmp.join("main");
        bare_git_folder(&main.join(".git"));
        fs::create_dir_all(main.join(".git/info")).unwrap();
        fs::write(main.join(".git/info/exclude"), "*.tmp\n").unwrap();
        let worktree = main.join(".git/worktrees/w");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join("commondir"), "../..\n").unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        let path = fsutil::path_string(&worktree);
        fs::write(checkout.join(".git"), format!("gitdir: {path}\r\n")).unwrap();
        assert_eq!(linked_worktree_main_root(&checkout), Some(main.clone()));
        assert!(git_info_exclude(&checkout).is_some());
        for text in [format!("gitdir:  {path}\n"), format!("gitdir: {path} \n")] {
            fs::write(checkout.join(".git"), &text).unwrap();
            assert_eq!(linked_worktree_main_root(&checkout), None, "{text:?}");
            assert_eq!(git_info_exclude(&checkout), None, "{text:?}");
        }
        fs::write(checkout.join(".git"), format!("gitdir: {path}\n")).unwrap();
        fs::write(worktree.join("commondir"), " ../..\n").unwrap();
        assert_eq!(linked_worktree_main_root(&checkout), None);
        assert_eq!(git_info_exclude(&checkout), None);
    }

    /// An ignore file that is a link to another machine is neither read
    /// nor followed, and the encoding-aware reader refuses such a link.
    #[cfg(unix)]
    #[test]
    fn ignore_files_linked_to_another_machine_are_not_read() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        fs::write(tmp.join("rules"), "*.tmp\n").unwrap();
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let remote = format!("/{}", tmp.join("rules").display());
        symlink(&remote, root.join(".gitignore")).unwrap();
        symlink(&remote, root.join(".graphicleignore")).unwrap();
        let mut warnings = EncodingWarnings::default();
        assert!(
            load_dir_own_ignore(&root, true, &mut warnings)
                .unwrap()
                .is_empty()
        );
        assert!(warnings.read(&root.join(".gitignore")).is_err());
        // A local link is read as before.
        fs::remove_file(root.join(".gitignore")).unwrap();
        symlink(tmp.join("rules"), root.join(".gitignore")).unwrap();
        assert_eq!(
            load_dir_own_ignore(&root, true, &mut warnings)
                .unwrap()
                .len(),
            1
        );
    }

    /// The spelled-climb check with a Windows junction: a folder reached
    /// through a junction is checked where it leads and where it is spelled.
    #[cfg(windows)]
    #[test]
    fn a_junction_on_the_way_is_checked_both_ways() {
        let junction = |target: &Path, link: &Path| {
            Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|out| out.status.success())
        };
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let hostile = tmp.join("hostile");
        fs::create_dir_all(hostile.join("sub")).unwrap();
        fs::write(
            hostile.join(".git"),
            "gitdir: \\\\graphicle-test.invalid\\share\\g\n",
        )
        .unwrap();
        let clean = tmp.join("clean");
        fs::create_dir_all(clean.join("sub")).unwrap();
        if !junction(&hostile.join("sub"), &clean.join("link")) {
            return;
        }
        assert!(!git_dir_is_local(&clean.join("link")));
        assert!(git_dir_is_local(&clean.join("sub")));
        if junction(&clean.join("sub"), &hostile.join("link")) {
            assert!(!git_dir_is_local(&hostile.join("link")));
        }
        // A junction inside `.git` to a local folder is walked where it
        // leads.
        let repo = tmp.join("repo");
        bare_git_folder(&repo.join(".git"));
        let refs = tmp.join("refs-elsewhere");
        fs::create_dir_all(refs.join("heads")).unwrap();
        fs::remove_dir_all(repo.join(".git/refs")).unwrap();
        if junction(&refs, &repo.join(".git/refs")) {
            assert!(git_dir_is_local(&repo));
        }
    }

    /// 0.1.21 (C9): in a repository on a network share the user chose, git
    /// pointers and config values on that same share keep git (a linked
    /// worktree there names its git folder by the share's path); one on
    /// another host or share, or climbing out with `..`, does not, and a
    /// local folder still refuses them all. On Unix `//x` is the local
    /// `/x`, so a real folder spelled that way stands in for a share.
    #[cfg(unix)]
    #[test]
    fn git_pointers_on_the_chosen_share_keep_git() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let share = |path: &Path| PathBuf::from(format!("/{}", path.display()));
        // Looked at as a scan of that share looks, whatever other tests
        // scan meanwhile.
        let _scan = crate::extractors::markdown::enter_scan_root(Some(&share(&tmp)));
        let main = tmp.join("main");
        bare_git_folder(&main.join(".git"));
        fs::create_dir_all(main.join(".git/info")).unwrap();
        fs::write(main.join(".git/info/exclude"), "*.tmp\n").unwrap();
        let worktree = main.join(".git/worktrees/w");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join("commondir"), "../..\n").unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        let dot_git = checkout.join(".git");
        fs::write(
            &dot_git,
            format!("gitdir: {}\n", share(&worktree).display()),
        )
        .unwrap();
        let chosen = share(&checkout);
        assert!(git_dir_is_local(&chosen));
        assert!(git_dir_is_local(&chosen.join("sub/folder")));
        assert_eq!(
            git_info_exclude(&chosen),
            Some(main.join(".git/info/exclude"))
        );
        assert_eq!(linked_worktree_main_root(&chosen), Some(main.clone()));
        // The same checkout chosen as a local folder.
        assert!(!git_dir_is_local(&checkout));
        for away in [
            "//graphicle-test.invalid/share/w".to_string(),
            format!("{}/../../graphicle-test.invalid/s/w", share(&tmp).display()),
        ] {
            fs::write(&dot_git, format!("gitdir: {away}\n")).unwrap();
            assert!(!git_dir_is_local(&chosen), "{away}");
            assert_eq!(git_info_exclude(&chosen), None, "{away}");
            assert_eq!(linked_worktree_main_root(&chosen), None, "{away}");
        }

        // A config value naming a place on the share.
        let plain = tmp.join("plain");
        bare_git_folder(&plain.join(".git"));
        let on_share = format!(
            "[core]\n\texcludesFile = {}\n",
            share(&tmp.join("x")).display()
        );
        fs::write(plain.join(".git/config"), &on_share).unwrap();
        assert!(git_dir_is_local(&share(&plain)));
        assert!(!git_dir_is_local(&plain));
        for text in [
            "[core]\n\texcludesFile = //graphicle-test.invalid/s/x\n",
            "[remote \"origin\"]\n\turl = //graphicle-test.invalid/s/x.git\n",
        ] {
            fs::write(plain.join(".git/config"), text).unwrap();
            assert!(!git_dir_is_local(&share(&plain)), "{text}");
        }
    }

    /// 0.1.21 (C9): git's user-wide excludes file is the user's choice, read
    /// from a home folder or config on a network share during a scan of
    /// another folder (it was skipped, so files the user excluded were
    /// indexed); a link on the way to another machine is still refused, and
    /// a repository's own config never makes it look at the share. On Unix
    /// `//x` is the local `/x`, which stands in for a share.
    #[cfg(unix)]
    #[test]
    fn the_users_excludes_file_on_a_share_is_read_and_a_repositorys_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let share = |path: &Path| PathBuf::from(format!("/{}", path.display()));
        let repo = tmp.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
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
        let home = tmp.join("home");
        fs::create_dir_all(home.join(".config/git")).unwrap();
        fs::write(home.join("excludes"), "*.secret\n").unwrap();
        fs::write(home.join(".config/git/ignore"), "*.private\n").unwrap();
        let gitconfig = tmp.join("gitconfig");
        let configure = |value: &str| {
            let text = if value.is_empty() {
                String::new()
            } else {
                format!("[core]\n\texcludesFile = {value}\n")
            };
            fs::write(&gitconfig, text).unwrap();
        };
        let user = UserConfig {
            home: Some(share(&home).into()),
            xdg: None,
            global: Some(gitconfig.clone().into()),
        };
        let lines = |user: &UserConfig| {
            load_ignore_file_for(&repo, true, &mut EncodingWarnings::default(), user)
                .unwrap()
                .into_iter()
                .map(|(_, line)| line)
                .collect::<Vec<_>>()
        };
        // A scan of the local repository, which refuses network paths that
        // a scanned file names.
        let scan = crate::extractors::markdown::enter_scan_root(Some(&repo));
        let excludes = share(&home.join("excludes"));
        assert!(!fsutil::may_look_at(&excludes));
        configure(&excludes.display().to_string());
        assert_eq!(lines(&user), ["*.secret"]);
        configure("~/excludes");
        assert_eq!(lines(&user), ["*.secret"]);
        // git's default file, under the home folder or the XDG folder.
        configure("");
        assert_eq!(lines(&user), ["*.private"]);
        let xdg = UserConfig {
            home: None,
            xdg: Some(share(&home.join(".config")).into()),
            ..user.clone()
        };
        assert_eq!(lines(&xdg), ["*.private"]);
        // A link on the way from the share to another machine.
        std::os::unix::fs::symlink("//graphicle-test.invalid/s/x", home.join("away")).unwrap();
        configure(&share(&home.join("away")).display().to_string());
        assert!(lines(&user).is_empty());
        drop(scan);

        // The repository is on the share too: its own config may name a
        // file there, which is not the user's choice and is not read.
        let _scan = crate::extractors::markdown::enter_scan_root(Some(&share(&tmp)));
        let chosen = share(&repo);
        configure(&excludes.display().to_string());
        let found = global_excludes(&chosen, &user).unwrap();
        assert!(found.users);
        assert!(git(&[
            "config",
            "core.excludesFile",
            &excludes.display().to_string()
        ]));
        assert!(git_dir_is_local(&chosen));
        assert!(global_excludes(&chosen, &user).is_none());
    }

    /// 0.1.21 review (r2): a folder below the checkout's top that holds a
    /// `HEAD` is tested by git as a bare repository before git refuses it
    /// (`safe.bareRepository=explicit`): its `commondir` is read and the
    /// `objects/` and `refs/` it names are looked at, so a plain clone can
    /// ship such files. One that leads to another machine is refused; one
    /// that stays local keeps git. On Unix `//x` is the local path `/x`.
    #[cfg(unix)]
    #[test]
    fn a_folder_git_tests_as_a_bare_repository_is_checked() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        bare_git_folder(&away);
        let repo = tmp.join("repo");
        bare_git_folder(&repo.join(".git"));
        let sub = repo.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(git_dir_is_local(&sub));
        for value in [
            "//graphicle-test.invalid/share/c\n",
            "\\\\graphicle-test.invalid\\share\\c\n",
        ] {
            fs::write(sub.join("commondir"), value).unwrap();
            assert!(!git_dir_is_local(&sub), "{value:?}");
        }
        fs::write(sub.join("commondir"), b"\x80\n").unwrap();
        assert!(!git_dir_is_local(&sub));
        fs::write(sub.join("commondir"), "common\n").unwrap();
        fs::create_dir_all(sub.join("common")).unwrap();
        assert!(git_dir_is_local(&sub));
        symlink(
            format!("/{}", away.join("refs").display()),
            sub.join("common/refs"),
        )
        .unwrap();
        assert!(!git_dir_is_local(&sub));
        fs::remove_file(sub.join("commondir")).unwrap();
        assert!(git_dir_is_local(&sub));
        symlink(
            format!("/{}", away.join("objects").display()),
            sub.join("objects"),
        )
        .unwrap();
        assert!(!git_dir_is_local(&sub));
        // The checkout's top itself is not tested that way: its `.git` stops git.
        assert!(git_dir_is_local(&repo));
    }

    /// 0.1.21 review (r2): a folder first walked as part of an LFS object
    /// store (whose deeper folders are not listed) is walked in full when a
    /// link elsewhere in the git folder leads to it, whichever comes first.
    #[cfg(unix)]
    #[test]
    fn a_folder_walked_in_part_is_walked_again_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let fan = tmp.join("lfs/objects/ab");
        fs::create_dir_all(fan.join("heads")).unwrap();
        std::os::unix::fs::symlink("//graphicle-test.invalid/share/x", fan.join("heads/main"))
            .unwrap();
        let mut walk = GitTreeWalk::default();
        assert!(walk.folder_is_local(&fan, 3, GitPlace::LfsFanOut));
        assert!(!walk.folder_is_local(&fan, 1, GitPlace::Other));
    }

    /// 0.1.21 review (r2): pointer files and alternates are read as git
    /// reads their bytes. A `gitdir:` that is not Unicode is refused (it
    /// would be checked under replacement characters, a folder git never
    /// opens), and an alternates line ending in `\r` keeps it, as git does.
    #[cfg(unix)]
    #[test]
    fn pointers_are_read_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let checkout = tmp.join("checkout");
        bare_git_folder(&checkout.join(".g"));
        fs::write(checkout.join(".git"), "gitdir: .g\n").unwrap();
        assert!(git_dir_is_local(&checkout));
        fs::write(checkout.join(".git"), b"gitdir: \x80\n").unwrap();
        assert!(!git_dir_is_local(&checkout));
        assert!(linked_worktree_main_root(&checkout).is_none());
        let plain = tmp.join("plain");
        bare_git_folder(&plain.join(".git"));
        let alternates = plain.join(".git/objects/info/alternates");
        fs::create_dir_all(tmp.join("alt")).unwrap();
        fs::write(&alternates, format!("{}\n", tmp.join("alt").display())).unwrap();
        assert!(git_dir_is_local(&plain));
        fs::write(&alternates, format!("{}\r\n", tmp.join("alt").display())).unwrap();
        assert!(!git_dir_is_local(&plain));
    }

    /// 0.1.21 review (r2): `core.worktree` is taken as written (git expands
    /// `~` and `%(prefix)/` only in the values it reads as path names), and
    /// a value's quoted spaces, which `git config --list` keeps, are kept
    /// when it is checked.
    #[cfg(unix)]
    #[test]
    fn config_values_are_checked_as_git_reads_them() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        fs::create_dir_all(git.join("~")).unwrap();
        fs::create_dir_all(git.join("%(prefix)")).unwrap();
        fs::create_dir_all(repo.join("linked")).unwrap();
        symlink(format!("/{}", away.display()), repo.join("away")).unwrap();
        symlink(format!("/{}", away.display()), repo.join(" linked")).unwrap();
        let config = |text: &str| fs::write(git.join("config"), text).unwrap();
        config("[core]\n\texcludesFile = linked/x\n");
        assert!(git_dir_is_local(&repo));
        for text in [
            "[core]\n\tworktree = ~/../../away\n",
            "[core]\n\tworktree = %(prefix)/../../away\n",
            "[core]\n\texcludesFile = \" linked/x\"\n",
            "[core]\n\tattributesFile = \":(optional) linked/x\"\n",
        ] {
            config(text);
            assert!(!git_dir_is_local(&repo), "{text}");
        }
    }

    /// 0.1.21 review (r2): an absolute `gitdir:` with `..` in it names one
    /// folder when links are followed first and another when Windows
    /// applies `..` to the text: the exclude file is looked at only when
    /// both stay local.
    #[cfg(unix)]
    #[test]
    fn the_exclude_file_is_found_only_when_both_readings_stay_local() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(away.join("info")).unwrap();
        fs::write(away.join("info/exclude"), "*.x\n").unwrap();
        let elsewhere = tmp.join("elsewhere");
        fs::create_dir_all(elsewhere.join("x")).unwrap();
        fs::create_dir_all(elsewhere.join("g/info")).unwrap();
        fs::write(elsewhere.join("g/info/exclude"), "*.y\n").unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        symlink(elsewhere.join("x"), checkout.join("lnk")).unwrap();
        let gitdir = format!("gitdir: {}/lnk/../g\n", checkout.display());
        fs::write(checkout.join(".git"), &gitdir).unwrap();
        fs::create_dir_all(checkout.join("g/info")).unwrap();
        fs::write(checkout.join("g/info/exclude"), "*.z\n").unwrap();
        assert!(git_info_exclude(&checkout).is_some());
        fs::remove_dir_all(checkout.join("g")).unwrap();
        symlink(format!("/{}", away.display()), checkout.join("g")).unwrap();
        assert!(git_info_exclude(&checkout).is_none());
    }

    /// 0.1.21 review (s2): an absolute `gitdir:` with `..` whose text form
    /// is a link to another machine names no exclude file, though links
    /// followed first lead to a git folder whose absolute `commondir` stays
    /// local; and a repository's `~/` path setting that climbs out of the
    /// home to a link to another machine keeps git out, while one under the
    /// home keeps git. On Unix `//x` is the local path `/x`.
    #[cfg(unix)]
    #[test]
    fn both_readings_of_a_gitdir_and_home_paths_are_checked() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let away = tmp.join("away");
        fs::create_dir_all(&away).unwrap();
        let common = tmp.join("common");
        fs::create_dir_all(common.join("info")).unwrap();
        fs::write(common.join("info/exclude"), "*.c\n").unwrap();
        let elsewhere = tmp.join("elsewhere");
        fs::create_dir_all(elsewhere.join("x")).unwrap();
        fs::create_dir_all(elsewhere.join("g")).unwrap();
        fs::write(
            elsewhere.join("g/commondir"),
            format!("{}\n", common.display()),
        )
        .unwrap();
        let checkout = tmp.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        symlink(elsewhere.join("x"), checkout.join("lnk")).unwrap();
        let gitdir = format!("gitdir: {}/lnk/../g\n", checkout.display());
        fs::write(checkout.join(".git"), &gitdir).unwrap();
        fs::create_dir_all(checkout.join("g")).unwrap();
        assert_eq!(
            git_info_exclude(&checkout),
            Some(common.join("info/exclude"))
        );
        fs::remove_dir_all(checkout.join("g")).unwrap();
        symlink(format!("/{}", away.display()), checkout.join("g")).unwrap();
        assert!(git_info_exclude(&checkout).is_none());

        // `~/` values, expanded from HOME as git expands them.
        let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
            return;
        };
        let home = PathBuf::from(home);
        assert_eq!(below_home(b"~"), Some(&b""[..]));
        assert_eq!(below_home(b"~/x"), Some(&b"x"[..]));
        assert_eq!(below_home(b"~user/x"), None);
        assert_eq!(below_home(b"x/~"), None);
        assert!(home_value_stays(b".gitignore"));
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let link = repo.join("away");
        symlink(format!("/{}", away.display()), &link).unwrap();
        let up = "../".repeat(home.components().count().saturating_sub(1));
        let climb = format!("{up}{}", link.display().to_string().trim_start_matches('/'));
        assert!(!home_value_stays(climb.as_bytes()), "{climb}");
        let config = |text: &str| fs::write(git.join("config"), text).unwrap();
        config("[core]\n\texcludesFile = ~/.gitignore\n");
        assert!(git_dir_is_local(&repo));
        config(&format!("[core]\n\texcludesFile = ~/{climb}\n"));
        assert!(!git_dir_is_local(&repo));
    }

    /// Final review: a `~` value whose rest is itself rooted, or that names
    /// another account's home, is refused instead of checked against a path
    /// git would not use.
    #[cfg(unix)]
    #[test]
    fn home_values_that_do_not_stay_below_the_home_are_refused() {
        assert!(!home_value_stays(b"//graphicle-test.invalid/share/x"));
        assert!(!home_value_stays(b"/etc/x"));
        if std::env::var_os("HOME").is_none_or(|home| home.is_empty()) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let tmp = fsutil::resolve_missing(dir.path()).unwrap();
        let repo = tmp.join("repo");
        let git = repo.join(".git");
        bare_git_folder(&git);
        let config = |text: &str| fs::write(git.join("config"), text).unwrap();
        config("[core]\n\texcludesFile = ~/.gitignore\n");
        assert!(git_dir_is_local(&repo));
        for value in [
            "~///graphicle-test.invalid/s/x",
            "~//etc/x",
            "~bin/../tmp/x",
            "~nobody/x",
        ] {
            config(&format!("[core]\n\texcludesFile = {value}\n"));
            assert!(!git_dir_is_local(&repo), "{value}");
        }
    }
}

#[cfg(test)]
mod wildcard_tests {
    use super::{wildcard, wildcard_reference};
    use rand::{Rng, SeedableRng};
    use rand_xorshift::XorShiftRng;

    #[test]
    fn greedy_matcher_agrees_with_the_memoized_reference() {
        let mut rng = XorShiftRng::seed_from_u64(1206);
        let text_chars = ['a', 'b', '.', '/', '[', ']', '-', 'é', '!', '*'];
        let pattern_chars = ['a', 'b', '.', '/', '*', '*', '?', '[', ']', '!', '-', 'é'];
        for _ in 0..60_000 {
            let t: String = (0..rng.gen_range(0..9))
                .map(|_| text_chars[rng.gen_range(0..text_chars.len())])
                .collect();
            let p: String = (0..rng.gen_range(0..8))
                .map(|_| pattern_chars[rng.gen_range(0..pattern_chars.len())])
                .collect();
            assert_eq!(
                wildcard(&t, &p),
                wildcard_reference(&t, &p),
                "text={t:?} pattern={p:?}"
            );
        }
        for (t, p) in [
            ("node_modules", "node_*"),
            ("foo.pyc", "*.py[co]"),
            ("a-b", "[a-c]-[!x]"),
            ("[x", "[x"),
            ("", "*"),
            ("", ""),
            ("abc", "a*b*c*"),
            ("mississippi", "m*iss*ppi"),
        ] {
            assert_eq!(wildcard(t, p), wildcard_reference(t, p), "{t:?} {p:?}");
        }
    }

    #[test]
    fn globstar_matcher_handles_trailing_and_repeated_globstars_without_blowup() {
        assert_eq!(super::EncodingWarnings::default().max_bytes, None);
        assert!(!super::match_anchored_ignore_pattern("a", "a/**"));
        assert!(super::match_anchored_ignore_pattern("a/b/c", "a/**"));
        assert!(!super::match_anchored_ignore_pattern(
            "a/b/c",
            "/**/**/**/d"
        ));

        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join(".gitignore"), "a/**\n!a/keep.txt\n").unwrap();
        std::fs::write(root.join("a/keep.txt"), "ok").unwrap();
        std::fs::write(root.join("a/drop.txt"), "no").unwrap();
        let mut warnings = super::EncodingWarnings::default();
        let mut state = super::IgnoreState::new(&root, &[], true, &mut warnings).unwrap();
        assert!(!state.is_scan_ignored(&root.join("a")));
        assert!(!state.is_scan_ignored(&root.join("a/keep.txt")));
        assert!(state.is_scan_ignored(&root.join("a/drop.txt")));

        let repeated = format!("{}/target", vec!["**"; 24].join("/"));
        let non_matching_path = vec!["seg"; 24].join("/");
        assert!(!super::match_anchored_ignore_pattern(
            &non_matching_path,
            &repeated
        ));
        assert!(super::match_anchored_ignore_pattern(
            &format!("{non_matching_path}/target"),
            &repeated
        ));

        let path_vec: Vec<String> = non_matching_path.split('/').map(str::to_string).collect();
        let pat_vec: Vec<String> = repeated.split('/').map(str::to_string).collect();
        let mut memo = std::collections::HashMap::new();
        assert!(!super::match_globstar_parts(
            &path_vec, &pat_vec, 0, 0, &mut memo
        ));
    }
}
