// Adapted from Graphify 0.9.103 (16218bfc), Apache-2.0; see NOTICE.md.
// Upstream: graphify/detect.py
//! Anchored ignore rules, tracked-file exemptions and reusable path predicates.
use crate::{
    Result, detect_documents, detect_types, fsutil, io_compat, path_syntax, paths, process,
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
#[derive(Default)]
pub struct EncodingWarnings {
    pub warned: HashSet<String>,
    pub messages: Vec<String>,
}
impl EncodingWarnings {
    pub fn read(&mut self, path: &Path) -> Result<String> {
        let raw = fs::read(path).map_err(|e| io_compat::read_error(&e, path))?;
        let utf8 = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        if let Ok(text) = std::str::from_utf8(utf8) {
            return Ok(text.into());
        }
        if raw.starts_with(b"\xff\xfe") || raw.starts_with(b"\xfe\xff") {
            let le = raw.starts_with(b"\xff\xfe");
            if raw.len() % 2 == 0 {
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
pub fn parse_gitignore_line(raw: &str) -> String {
    let line = raw
        .trim_end_matches(['\n', '\r'])
        .trim_start_matches(detect_types::py_space);
    if line.is_empty() || line.starts_with('#') {
        return String::new();
    }
    static INLINE: LazyLock<regex::Regex> =
        LazyLock::new(|| crate::regex_compat::compile(r"\s+#+[^\\].*$"));
    static TRAILING: LazyLock<fancy_regex::Regex> =
        LazyLock::new(|| fancy_regex::Regex::new(r"(?<!\\) +$").unwrap());
    let line = INLINE.replace_all(line, "").replace("\\#", "#");
    paths::nfc(&TRAILING.replace_all(&line, ""))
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
/// Whether git may be run in `root` (GHSA-g6c9-j4vm-mwq4): false when the
/// `.git` git would find there, in `root` or the nearest folder above it, is
/// a file whose `gitdir:`, or the `commondir` that directory holds, names a
/// UNC path ([`fsutil::is_unc_like`]). git would open that path, and Windows
/// would then authenticate to the host it names. A repository whose `.git`
/// points there is read without git, as one with no git at all.
pub fn git_dir_is_local(root: &Path) -> bool {
    // git climbs from its working folder after `git -C root`: with links
    // resolved on Unix, as spelled on Windows. Both are checked.
    let Ok(resolved) = fsutil::resolve_missing(root) else {
        return false;
    };
    let spelled = absolute_lexical(root);
    git_dir_is_local_from(&resolved) && (spelled == resolved || git_dir_is_local_from(&spelled))
}
fn git_dir_is_local_from(root: &Path) -> bool {
    for folder in root.ancestors() {
        let dot_git = folder.join(".git");
        if fsutil::link_points_remote(&dot_git) {
            return false;
        }
        if dot_git.is_dir() {
            // Links from the parts git looks at to another machine are
            // refused here, not climbed past.
            if !git_dir_files_are_local(&dot_git) {
                return false;
            }
            // git passes over a `.git` folder that is not a repository and
            // keeps climbing, so the folders above are checked too.
            if git_takes_as_repository(&dot_git) {
                return true;
            }
            continue;
        }
        if dot_git.is_file() {
            return git_file_is_local(folder, &dot_git);
        }
    }
    true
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
    let common = match fsutil::read_local(&dot_git.join("commondir")) {
        Ok(raw) => {
            let raw = String::from_utf8_lossy(&raw).into_owned();
            let Some(raw) = pointer_value(&raw) else {
                return false;
            };
            match fsutil::resolve_missing(&dot_git.join(raw)) {
                Ok(common) => common,
                Err(_) => return false,
            }
        }
        Err(e) if fsutil::is_refusal(&e) => return false,
        Err(_) => dot_git.to_path_buf(),
    };
    ["objects", "refs"].iter().all(|part| {
        let path = common.join(part);
        !fsutil::link_points_remote(&path) && path.is_dir()
    })
}
fn git_file_is_local(root: &Path, dot_git: &Path) -> bool {
    let Ok(text) = fsutil::read_local(dot_git) else {
        return true;
    };
    let text = String::from_utf8_lossy(&text);
    let Some(value) = text.strip_prefix("gitdir:") else {
        return true;
    };
    // git keeps any further spaces as part of the path: a value with stray
    // spaces is refused rather than read differently from git.
    let Some(value) = pointer_value(value.strip_prefix(' ').unwrap_or(value)) else {
        return false;
    };
    let given = Path::new(value);
    if fsutil::is_unc_like(given) {
        return false;
    }
    let gd = if given.is_absolute() {
        given.to_path_buf()
    } else {
        root.join(given)
    };
    !fsutil::link_points_remote(&gd) && git_dir_files_are_local(&gd)
}
/// Whether the files git reads from the git directory `gd` keep it local:
/// none of the parts git opens first (`HEAD`, `objects`, `refs`, `index`,
/// `packed-refs`, here or in the common directory) is a link to another
/// machine, no `commondir` or `objects/info/alternates` names another
/// machine, and no config (here or in the common directory) includes another
/// file or holds a value naming another machine. git follows all of them, and
/// an archive or vendored checkout can ship any of them.
fn git_dir_files_are_local(gd: &Path) -> bool {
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
    // `None`: the file, or a link on the way to it, is on another machine.
    let text = |path: PathBuf| match fsutil::read_local(&path) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if fsutil::is_refusal(&e) => None,
        Err(_) => Some(String::new()),
    };
    // A quoted line is C-unquoted by git (`\134` is a backslash): refused
    // rather than unquoted here.
    let remote = |value: &str| {
        let value = value.trim();
        value.starts_with('"') || fsutil::remote_spelling(value.as_bytes())
    };
    let Some(commondir) = text(gd.join("commondir")) else {
        return false;
    };
    if remote(&commondir) || (!commondir.is_empty() && pointer_value(&commondir).is_none()) {
        return false;
    }
    let common = match commondir.trim() {
        "" => gd.to_path_buf(),
        raw if Path::new(raw).is_absolute() => PathBuf::from(raw),
        raw => gd.join(raw),
    };
    if fsutil::link_points_remote(&common) || linked_away(&common) {
        return false;
    }
    let mut seen = HashSet::new();
    if !alternates_are_local(&common.join("objects"), 0, &mut seen, &text, &remote) {
        return false;
    }
    [
        gd.join("config"),
        common.join("config"),
        gd.join("config.worktree"),
    ]
    .iter()
    .all(|path| git_config_is_local(path))
}
/// Whether the alternate object folders git reads from `objects` stay
/// local: each line of `info/alternates`, taken relative to `objects` as git
/// takes it, may not name another machine or pass through a link to one, and
/// the alternates of each alternate are checked in turn, to the depth git
/// follows (5).
fn alternates_are_local(
    objects: &Path,
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    text: &dyn Fn(PathBuf) -> Option<String>,
    remote: &dyn Fn(&str) -> bool,
) -> bool {
    // Each folder is checked once; more than 256 in all is refused rather
    // than walked (a file of `.` lines would otherwise multiply the work).
    if depth > 5 || !seen.insert(objects.to_path_buf()) {
        return true;
    }
    if seen.len() > 256 {
        return false;
    }
    let Some(alternates) = text(objects.join("info/alternates")) else {
        return false;
    };
    // git reads the file as a C string, which ends at a NUL byte.
    if alternates.contains('\0') {
        return false;
    }
    alternates.lines().all(|line| {
        if line.is_empty() || line.starts_with('#') {
            return true;
        }
        // git takes the line as it is, spaces included: a line that does
        // not equal its trimmed form is refused rather than guessed at.
        if line != line.trim() || remote(line) {
            return false;
        }
        match fsutil::resolve_missing(&objects.join(line)) {
            Ok(alternate) => alternates_are_local(&alternate, depth + 1, seen, text, remote),
            Err(_) => false,
        }
    })
}
/// Whether a git config file keeps git local: no `include.*` or
/// `includeIf.*` key and no value naming another machine. git itself reads
/// it (`--no-includes`, so nothing else is opened), since its quoting,
/// continued lines and byte order mark are easy to read differently. The
/// answer is kept per file content, as a sync and each answer ask again.
fn git_config_is_local(path: &Path) -> bool {
    static SEEN: LazyLock<Mutex<HashMap<(PathBuf, u64), bool>>> = LazyLock::new(Default::default);
    let Ok(real) = fsutil::resolve_missing(path) else {
        return false;
    };
    if !real.is_file() {
        return true;
    }
    let Ok(content) = fs::read(&real) else {
        return false;
    };
    let key = (real.clone(), {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        content.hash(&mut hasher);
        hasher.finish()
    });
    if let Some(local) = SEEN.lock().ok().and_then(|seen| seen.get(&key).copied()) {
        return local;
    }
    // Run from an empty folder of our own, with git's search stopped above
    // it: `git config` looks for a repository in its working folder first,
    // and the process's own working folder may be the repository itself.
    let Some(probe) = git_probe_folder() else {
        return false;
    };
    let run = process::capture(
        Command::new("git")
            .args(fsutil::GIT_SAFE_ARGS)
            .args(["config", "--no-includes", "--list", "-z", "--file"])
            .arg(&real)
            .current_dir(&probe)
            .env("GIT_CEILING_DIRECTORIES", probe.parent().unwrap_or(&probe)),
        Duration::from_secs(10),
    );
    let local = match run {
        Ok(output) if output.success => output
            .stdout
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .all(|entry| {
                let (key, value) = match entry.iter().position(|b| *b == b'\n') {
                    Some(at) => (&entry[..at], &entry[at + 1..]),
                    None => (entry, &entry[entry.len()..]),
                };
                let key = key.to_ascii_lowercase();
                !key.starts_with(b"include.")
                    && !key.starts_with(b"includeif.")
                    && !runs_a_command(&key, value.trim_ascii())
                    && !fsutil::remote_spelling(without_path_magic(value.trim_ascii()))
            }),
        // git cannot read it: do not run git on it.
        Ok(_) => false,
        // No git, a timeout or a failed start: git is not run on it, and the
        // answer is not kept, so a later call asks again.
        Err(_) => return false,
    };
    if let Ok(mut seen) = SEEN.lock() {
        seen.insert(key, local);
    }
    local
}
/// Whether a config key (lowercased) names a command that the git commands
/// Graphicle runs (`status`, `ls-files`, `rev-parse`, `config`) may start: a
/// filter driver, which `git status` runs on changed files. Settings those
/// commands never use, such as `core.sshCommand`, stay allowed so ordinary
/// checkouts keep git. Git LFS's
/// own filter lines, as `git lfs install` writes them, are allowed.
fn runs_a_command(key: &[u8], value: &[u8]) -> bool {
    let Ok(key) = std::str::from_utf8(key) else {
        return true;
    };
    if let Some(rest) = key.strip_prefix("filter.") {
        let lfs = match rest {
            "lfs.clean" => &b"git-lfs clean -- %f"[..],
            "lfs.smudge" => b"git-lfs smudge -- %f",
            "lfs.process" => b"git-lfs filter-process",
            _ => b"",
        };
        let command = [".clean", ".smudge", ".process"]
            .iter()
            .any(|end| rest.ends_with(end));
        return command && value != lfs;
    }
    // `core.fsmonitor` is turned off on every spawn (`GIT_SAFE_ARGS`), so a
    // checkout that sets it keeps git.
    false
}
/// An empty folder of this process's own, created with a random name in the
/// temporary folder (left there, empty, at exit), for running `git config --file` outside
/// any repository.
fn git_probe_folder() -> Option<PathBuf> {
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
    let value = match value.strip_prefix(b":(") {
        Some(rest) => rest
            .iter()
            .position(|b| *b == b')')
            .map_or(value, |at| rest[at + 1..].trim_ascii_start()),
        None => value,
    };
    // git puts its install folder in place of `%(prefix)/`, but keeps the
    // rest as written when the rest is itself absolute (`//host/share`).
    value.strip_prefix(b"%(prefix)/").unwrap_or(value)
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
    if !git_dir_is_local(&vcs) || !vcs.join(".git").exists() {
        return (files, dirs);
    }
    let run = process::capture(
        Command::new("git")
            .args(fsutil::GIT_SAFE_ARGS)
            .arg("-C")
            .arg(&vcs)
            .args(["ls-files", "-z", "--cached"])
            .env("GIT_OPTIONAL_LOCKS", "0"),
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
        let text = fs::read(&git)
            .ok()
            .map(|b| detect_documents::decode_ignore(&b))
            .unwrap_or_default();
        let value = text
            .trim_matches(detect_types::py_space)
            .strip_prefix("gitdir:")?
            .trim_matches(detect_types::py_space);
        let given = Path::new(value);
        // A UNC gitdir or commondir would make Windows authenticate to the
        // host it names when looked at (Graphify 0.9.115, GHSA-g6c9-j4vm-mwq4):
        // such a repository has no exclude file.
        if fsutil::is_unc_like(given) {
            return None;
        }
        let gd = if given.is_absolute() {
            given.to_path_buf()
        } else {
            fsutil::resolve_missing(&root.join(given)).ok()?
        };
        if fsutil::link_points_remote(&gd) {
            return None;
        }
        let common = gd.join("commondir");
        let text = match fsutil::read_local(&common) {
            Ok(bytes) => detect_documents::decode_ignore(&bytes),
            Err(e) if fsutil::is_refusal(&e) => return None,
            Err(_) => String::new(),
        };
        let raw = text.trim_matches(detect_types::py_space);
        if raw.is_empty() {
            gd
        } else {
            let cd = Path::new(raw);
            if fsutil::is_unc_like(cd) {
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
    (!fsutil::link_points_remote(&exclude) && exclude.is_file()).then_some(exclude)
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
        if file.exists() {
            for raw in fsutil::split_lines(&warnings.read(&file)?) {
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
    if !git_dir_is_local(vcs_root) || !vcs_root.join(".git").exists() {
        return None;
    }
    let configured = process::capture(
        Command::new("git")
            .args(fsutil::GIT_SAFE_ARGS)
            .arg("-C")
            .arg(vcs_root)
            .args(["config", "--path", "--get", "core.excludesFile"])
            .env("GIT_OPTIONAL_LOCKS", "0"),
        Duration::from_secs(10),
    )
    .ok()
    .filter(|output| output.success)
    .map(|output| {
        String::from_utf8_lossy(&output.stdout)
            .trim_matches(detect_types::py_space)
            .to_owned()
    })
    .unwrap_or_default();
    let home = || {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    };
    let path = if !configured.is_empty() {
        let path = if configured == "~" {
            home()
        } else if let Some(rest) = configured.strip_prefix("~/") {
            home().join(rest)
        } else {
            PathBuf::from(&configured)
        };
        if path.is_absolute() {
            path
        } else {
            vcs_root.join(path)
        }
    } else {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|xdg| !xdg.is_empty() && Path::new(xdg).is_absolute())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".config"));
        base.join("git").join("ignore")
    };
    // A repository's own config can set core.excludesFile; one on another
    // machine is not looked at (GHSA-g6c9-j4vm-mwq4).
    (!fsutil::is_unc_like(&path) && !fsutil::link_points_remote(&path) && path.is_file())
        .then_some(path)
}
pub fn load_ignore_file(
    root: &Path,
    gitignore: bool,
    warnings: &mut EncodingWarnings,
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
    if let Some(global) = gitignore.then(|| git_global_excludes(&ceiling)).flatten() {
        for raw in fsutil::split_lines(&warnings.read(&global)?) {
            let line = parse_gitignore_line(raw);
            if !line.is_empty() {
                patterns.push((ceiling.clone(), line));
            }
        }
    }
    if let Some(exclude) = gitignore.then(|| git_info_exclude(&ceiling)).flatten() {
        for raw in fsutil::split_lines(&warnings.read(&exclude)?) {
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
pub fn match_globstar_parts(
    path: &[String],
    pattern: &[String],
    i: usize,
    j: usize,
    memo: &mut HashMap<(usize, usize), bool>,
) -> bool {
    if let Some(v) = memo.get(&(i, j)) {
        return *v;
    }
    let value = if j == pattern.len() {
        i == path.len()
    } else if pattern[j] == "**" {
        if j == pattern.len() - 1 {
            i < path.len()
        } else {
            match_globstar_parts(path, pattern, i, j + 1, memo)
                || (i < path.len() && match_globstar_parts(path, pattern, i + 1, j, memo))
        }
    } else {
        i < path.len()
            && wildcard(&path[i], &pattern[j])
            && match_globstar_parts(path, pattern, i + 1, j + 1, memo)
    };
    memo.insert((i, j), value);
    value
}
pub fn match_anchored_ignore_pattern(path: &str, pattern: &str) -> bool {
    let path = path.split('/').map(str::to_owned).collect::<Vec<_>>();
    let pattern = pattern.split('/').map(str::to_owned).collect::<Vec<_>>();
    if !pattern.iter().any(|p| p == "**") {
        return path.len() == pattern.len()
            && path.iter().zip(&pattern).all(|(a, b)| wildcard(a, b));
    }
    match_globstar_parts(&path, &pattern, 0, 0, &mut HashMap::new())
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
        if detect_types::contains(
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
    let content = fs::read(&dot_git).ok()?;
    let content = String::from_utf8_lossy(&content);
    let content = content.trim();
    let gitdir = content.strip_prefix("gitdir:")?.trim();
    let mut gd = PathBuf::from(gitdir);
    // Never look under a UNC gitdir or commondir (GHSA-g6c9-j4vm-mwq4).
    if fsutil::is_unc_like(&gd) {
        return None;
    }
    // Resolved whether absolute or not, so a link on the way is checked.
    gd = fsutil::resolve_missing(&directory.join(gd)).ok()?;
    let raw = fsutil::read_local(&gd.join("commondir")).ok()?;
    let raw = String::from_utf8_lossy(&raw);
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut cd = PathBuf::from(raw);
    if fsutil::is_unc_like(&cd) {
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
    /// never followed, and git is not run beside it (Graphify 0.9.115,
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
}
