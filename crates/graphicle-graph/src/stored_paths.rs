//! Paths that stand in the files Graphicle keeps beside a project: the keys
//! of `manifest.json`, the `source_file` of a graph's nodes and edges, the
//! folder in `.graphicle_root`, the sources of the learning sidecar, a
//! `source_file` a model answered.
//!
//! A repository can ship its own output folder, so such a path is no choice
//! of the user's. On Windows, looking at a path on another machine (`exists`,
//! `metadata`, `canonicalize`, `open`) connects to that machine with the
//! user's account (GHSA-g6c9-j4vm-mwq4), so every reader asks a [`Home`]
//! first, during a scan or not. A project the user keeps on a network share
//! goes on working: paths on that same share are admitted, and so are those
//! on a share the user chose in this process ([`is_chosen`]).
use crate::{Result, fsutil};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(not(test))]
static CHOSEN: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
// Per thread in the unit tests, which share one process: the share one test
// chooses is no choice of another's.
#[cfg(test)]
thread_local! {
    static CHOSEN: std::cell::RefCell<BTreeSet<String>> =
        const { std::cell::RefCell::new(BTreeSet::new()) };
}

fn with_chosen<T>(f: impl FnOnce(&mut BTreeSet<String>) -> T) -> T {
    #[cfg(not(test))]
    {
        f(&mut CHOSEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }
    #[cfg(test)]
    {
        CHOSEN.with(|chosen| f(&mut chosen.borrow_mut()))
    }
}

/// Record the share `share` ([`fsutil::share_home`]) as one the user chose.
pub(crate) fn choose_share(share: &str) {
    with_chosen(|chosen| {
        if !chosen.contains(share) {
            chosen.insert(share.to_owned());
        }
    });
}

/// Record that the user named `folder` (a project to read, to serve or to
/// watch): when it lies on a network share, paths on that share may be looked
/// at from here on ([`is_chosen`]). Nothing for a local folder. Never for a
/// folder that a file of a project names.
pub fn choose_folder(folder: &Path) {
    if let Some(share) = fsutil::share_home(folder) {
        choose_share(&share);
    }
}

/// [`fsutil::chosen_folder_leads_away`] for the program: the folder is one
/// the user named ([`choose_folder`]).
pub fn chosen_folder_leads_away(folder: &Path) -> bool {
    choose_folder(folder);
    fsutil::chosen_folder_leads_away(folder)
}

/// Whether an environment variable of this name holds a folder or a file the
/// user set: a home, a folder of the system, a setting of Graphicle's. Others
/// can repeat what a repository says (`GRAPHICLE_CHANGED`, the file names
/// Git's hook hands to the rebuild; `GIT_AUTHOR_NAME` in a hook of Git's).
fn names_a_folder(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    !name.starts_with("GRAPHICLE_CHANGED")
        && (name.starts_with("GRAPHICLE_")
            || ["_HOME", "_DIR", "_ROOT"]
                .iter()
                .any(|end| name.ends_with(end))
            || [
                "HOME",
                "USERPROFILE",
                "HOMESHARE",
                "APPDATA",
                "LOCALAPPDATA",
                "PROGRAMDATA",
                "GIT_CONFIG_GLOBAL",
                "GIT_CONFIG_SYSTEM",
                "PWD",
                "TEMP",
                "TMP",
                "TMPDIR",
            ]
            .contains(&name.as_str()))
}

/// The shares the user named to start this process: in the options of its
/// command line that take a path (`--graph X`, `--folder=X`) and in its
/// environment ([`names_a_folder`]). An argument without an option is a path
/// only by the command's definition: the engine's command line asks
/// `cli::path_arguments`, and another program names the folder it was given
/// ([`choose_folder`]). The text of a question is never one.
fn given_at_start() -> &'static BTreeSet<String> {
    static GIVEN: OnceLock<BTreeSet<String>> = OnceLock::new();
    GIVEN.get_or_init(|| {
        let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let environment = std::env::vars_os()
            .filter(|(name, _)| names_a_folder(&name.to_string_lossy()))
            .map(|(_, value)| value);
        option_paths(&arguments)
            .into_iter()
            .chain(environment)
            .map(PathBuf::from)
            .filter(|path| fsutil::is_unc_like(path))
            .filter_map(|path| fsutil::share_home(&path))
            .collect()
    })
}

/// The values of the options among `arguments` that take a path in this
/// command line or in that of the `graphicle` program.
fn option_paths(arguments: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    const PROGRAM_OPTIONS: [&str; 5] = ["config", "config-path", "data-dir", "folder", "project"];
    let takes_path = |option: &str| {
        crate::cli::PATH_OPTIONS.contains(&option) || PROGRAM_OPTIONS.contains(&option)
    };
    let mut found = vec![];
    for (at, argument) in arguments.iter().enumerate() {
        let Some(option) = argument.to_str().and_then(|text| text.strip_prefix("--")) else {
            continue;
        };
        match option.split_once('=') {
            Some((name, value)) if takes_path(name) => found.push(value.into()),
            None if takes_path(option) => found.extend(arguments.get(at + 1).cloned()),
            _ => {}
        }
    }
    found
}

/// Whether `path` is local or on a share the user chose in this process: the
/// share of the working folder, one named in the options or the
/// environment, or one of a folder named since ([`choose_folder`]). Judged on
/// its text alone.
pub fn is_chosen(path: &Path) -> bool {
    if !fsutil::is_unc_like(path) {
        return true;
    }
    let on = |share: &String| !fsutil::leaves_share(Some(share), path);
    std::env::current_dir()
        .ok()
        .and_then(|folder| fsutil::share_home(&folder))
        .is_some_and(|share| on(&share))
        || given_at_start().iter().any(on)
        || with_chosen(|chosen| chosen.iter().any(on))
}

/// Where the file lies whose stored paths are read, for what they may name.
#[derive(Clone, Debug)]
pub(crate) struct Home(Option<String>);

impl Home {
    /// Of the project or output folder `folder`, which the user chose.
    pub(crate) fn of(folder: &Path) -> Self {
        Self(fsutil::share_home(folder))
    }
    /// Whether `path` as spelled is on this computer, on the share the folder
    /// is on, or on one the user chose.
    pub(crate) fn admits(&self, path: &Path) -> bool {
        !fsutil::leaves_share(self.0.as_deref(), path) || is_chosen(path)
    }
    /// [`Home::admits`], and no link on the way to `path` leads to another
    /// machine: `exists` and the like may follow it.
    pub(crate) fn may_follow(&self, path: &Path) -> bool {
        if !self.admits(path) {
            return false;
        }
        let path = crate::detect_ignore::absolute_lexical(path);
        // The folder's answer is remembered, so many files of one folder
        // cost one look each.
        path.parent().is_none_or(fsutil::may_use_output)
            && !(fsutil::is_link(&path) && fsutil::chosen_folder_leads_away(&path))
    }
    pub(crate) fn exists(&self, path: &Path) -> bool {
        self.may_follow(path) && path.exists()
    }
    pub(crate) fn is_file(&self, path: &Path) -> bool {
        self.may_follow(path) && path.is_file()
    }
    pub(crate) fn is_dir(&self, path: &Path) -> bool {
        self.may_follow(path) && path.is_dir()
    }
    /// `path` with links resolved; as spelled when it may not be looked at.
    pub(crate) fn resolved(&self, path: &Path) -> PathBuf {
        if self.admits(path) {
            crate::extractors::resolution::resolved(path)
        } else {
            path.to_path_buf()
        }
    }
}

/// [`Home::admits`] for a source path met while a graph of the project at
/// `root` is built (`None`: no root is known). Costs nothing for a path that
/// is spelled as a local one.
pub(crate) fn admitted(root: Option<&Path>, path: &Path) -> bool {
    !fsutil::is_unc_like(path) || Home(root.and_then(fsutil::share_home)).admits(path)
}

/// Whether `path`, a file or folder in an output folder, is there, asked
/// without following a link to another machine.
pub(crate) fn present(path: &Path) -> bool {
    !fsutil::chosen_folder_leads_away(path) && path.exists()
}

/// Whether the file at `path` is one the secret-file filter refuses, by its
/// own name or by that of the file a link on the way leads to: a link
/// `docs/notes.md -> ../.env` is `.env`.
pub fn names_secret(path: &Path) -> bool {
    crate::detect::is_sensitive(path)
        || fsutil::resolve_missing(path)
            .is_ok_and(|real| real != path && crate::detect::is_sensitive(&real))
}

/// The bytes of a file that Graphicle itself writes in an output folder (the
/// report, the labels, the learning sidecar), at most `limit`. Graphicle
/// replaces a link at such a name, so a link there came with the folder and
/// is refused, as is a pipe or a device: what it names is no output of
/// Graphicle's, and its text is not repeated in an answer.
pub(crate) fn read_own(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    if fsutil::chosen_folder_leads_away(path) || fsutil::is_link(path) {
        return Err(fsutil::refused());
    }
    let file = fsutil::open_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("larger than {limit} bytes"),
        ));
    }
    Ok(bytes)
}

/// What the `.graphicle_root` file in an output folder records.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecordedRoot {
    /// No readable file, or an empty one.
    Missing,
    /// A folder on another machine than the output folder's own share.
    Elsewhere(String),
    /// The folder as written: absolute, or relative to where the build ran.
    Folder(PathBuf),
}

/// The folder recorded in `out`'s `.graphicle_root`, judged on its text.
pub(crate) fn recorded_root(out: &Path) -> RecordedRoot {
    let Some(text) = fsutil::read_chosen(&out.join(".graphicle_root"))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return RecordedRoot::Missing;
    };
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        RecordedRoot::Missing
    } else if Home::of(out).admits(Path::new(text)) {
        RecordedRoot::Folder(text.into())
    } else {
        RecordedRoot::Elsewhere(text.into())
    }
}

/// The absolute folder `out`'s `.graphicle_root` names, resolved, when it is
/// there and may be looked at. The marker of an output folder the user keeps
/// outside the project names the project this way.
pub(crate) fn root_marker(out: &Path) -> Option<PathBuf> {
    let home = Home::of(out);
    let marker = out.join(".graphicle_root");
    if !home.may_follow(&marker) {
        return None;
    }
    let root = PathBuf::from(crate::cli_commands::root_marker_text(&marker)?);
    if !root.is_absolute() || !home.admits(&root) {
        return None;
    }
    let resolved = fsutil::resolve_missing(&root).ok()?;
    home.is_dir(&resolved).then_some(resolved)
}

/// An error when the graph file `graph` leads to another machine: the file
/// itself, through a link on the way, or, in an output folder, through one of
/// the files beside it that are read with it.
pub(crate) fn check_graph_file(graph: &Path) -> Result<()> {
    let folder = graph.parent().unwrap_or(Path::new(""));
    let is_output = folder.file_name().is_some_and(|name| {
        name == crate::paths::DEFAULT_OUT_DIR || name == crate::paths::OUT_DIR_NAME.as_str()
    });
    let away = if fsutil::chosen_folder_leads_away(graph) {
        graph
    } else if is_output && fsutil::output_leads_away(folder) {
        folder
    } else if fsutil::is_link(graph)
        && std::fs::metadata(graph).is_ok_and(|meta| !meta.is_file() && !meta.is_dir())
    {
        // A device or a pipe, which has no end to read to.
        return Err(format!("{} is a link to no regular file", graph.display()).into());
    } else {
        return Ok(());
    };
    Err(format!(
        "{} leads to another machine through a symbolic link; it is not used",
        away.display()
    )
    .into())
}

/// What Graphicle makes in an output folder besides its `.graphicle*` files
/// and `graph.json`, and what a system or a user puts in any folder.
const OUTPUT_NAMES: [&str; 14] = [
    "cache",
    "converted",
    "lost+found",
    "manifest.json",
    "memory",
    "needs_update",
    "obsidian",
    "reflections",
    "transcripts",
    "wiki",
    ".DS_Store",
    ".gitignore",
    "desktop.ini",
    "Thumbs.db",
];

/// An error when the output folder `out` may not be used: it leads to another
/// machine ([`fsutil::output_leads_away`]), or it is a link to a folder that
/// holds other files and nothing of Graphicle's. A link the user made to keep
/// the output on another disk leads to a new folder or to one Graphicle has
/// written in; a link that came with the repository can lead to any folder,
/// whose `manifest.json` or `cost.json` would be overwritten.
pub(crate) fn check_output_folder(out: &Path) -> Result<()> {
    if fsutil::output_leads_away(out) {
        return Err(format!(
            "{} leads to another machine; nothing is read or written there",
            out.display()
        )
        .into());
    }
    // An absolute output folder is the user's own setting, not the project's.
    if !fsutil::is_link(out) || Path::new(crate::paths::OUT_DIR.as_str()).is_absolute() {
        return Ok(());
    }
    let mut foreign = false;
    for entry in std::fs::read_dir(out).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".graphicle") || name == "graph.json" {
            return Ok(());
        }
        foreign |= !OUTPUT_NAMES.contains(&name.as_ref());
    }
    if foreign {
        return Err(format!(
            "{} is a link to a folder with other files in it; nothing is written there \
             (link it to an empty folder, or set GRAPHICLE_OUT)",
            out.display()
        )
        .into());
    }
    Ok(())
}

/// The path fields of a graph's records.
const PATH_KEYS: [&str; 5] = [
    "source_file",
    "definition_file",
    "target_file",
    "target_path",
    "origin_file",
];

/// Blank the path fields of a stored graph's records that name another
/// machine than the graph's own `home`, so no later step looks at one. The
/// records stay, without that source.
pub(crate) fn drop_remote_sources(graph: &mut Value, home: &Home) {
    let Some(graph) = graph.as_object_mut() else {
        return;
    };
    for (key, value) in graph.iter_mut() {
        match key.as_str() {
            "nodes" | "links" | "edges" | "hyperedges" | "raw_calls" => {
                drop_from_records(value, home);
            }
            "graph" => {
                if let Some(nested) = value.get_mut("hyperedges") {
                    drop_from_records(nested, home);
                }
            }
            _ => {}
        }
    }
}

fn drop_from_records(records: &mut Value, home: &Home) {
    for record in records.as_array_mut().into_iter().flatten() {
        drop_from_record(record, home, 0);
    }
}

/// The fields of one record, and of those inside it (the declaration sites
/// of a C++ fold, the call sites of a reversed call).
fn drop_from_record(record: &mut Value, home: &Home, depth: usize) {
    if depth > 4 {
        return;
    }
    match record {
        Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                match value {
                    Value::String(path)
                        if !home.admits(Path::new(path)) && PATH_KEYS.contains(&key.as_str()) =>
                    {
                        path.clear();
                    }
                    Value::Array(files) if key == "_cpp_reconcile_files" => files.retain(|file| {
                        file.as_str()
                            .is_none_or(|file| home.admits(Path::new(file)))
                    }),
                    Value::Object(_) | Value::Array(_) => {
                        drop_from_record(value, home, depth + 1);
                    }
                    _ => {}
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                drop_from_record(item, home, depth + 1);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A path on another machine is admitted on the share the project is on,
    /// or on one the user named, in every spelling of that share.
    #[test]
    fn paths_on_the_users_own_share_are_admitted() {
        let local = Home::of(Path::new("/work/repo"));
        let share = Home(Some("//nas/work".into()));
        for path in [
            "//nas/work/other/a.py",
            r"\\nas\work\repo\a.py",
            r"\\?\UNC\NAS\work\repo\a.py",
            "//?/UNC/nas/work/a.py",
        ] {
            assert!(!local.admits(Path::new(path)), "{path}");
            assert!(share.admits(Path::new(path)), "{path}");
        }
        for path in [
            "//files.example/work/a.py",
            "//nas/other/a.py",
            r"\\files.example@SSL\DavWWWRoot\a.py",
            r"\\.\UNC\files.example\s\a.py",
            r"\\.\pipe\x",
            r"\??\UNC\files.example\s\a.py",
            r"/\files.example/s/a.py",
            r"\\nas\work\..\..\files.example\s",
        ] {
            assert!(!local.admits(Path::new(path)), "{path}");
            assert!(!share.admits(Path::new(path)), "{path}");
        }
        for path in [
            "src/a.py",
            "/work/repo/a.py",
            r"C:\repo\a.py",
            r"\\?\C:\repo\a.py",
            "",
        ] {
            assert!(local.admits(Path::new(path)), "{path}");
            assert!(share.admits(Path::new(path)), "{path}");
        }
        assert!(!is_chosen(Path::new("//nas/work/a.py")));
        choose_folder(Path::new("//nas/work/repo"));
        assert!(is_chosen(Path::new("//nas/work/a.py")));
        assert!(local.admits(Path::new("//nas/work/a.py")));
        assert!(!local.admits(Path::new("//nas/private/a.py")));
        // Naming a local folder chooses no share.
        choose_folder(Path::new("/work/repo"));
        assert!(!is_chosen(Path::new("//work/repo/a.py")));
    }

    #[test]
    fn text_in_arguments_and_environment_chooses_no_share() {
        let paths = |line: &[&str]| {
            let line: Vec<std::ffi::OsString> = line.iter().map(Into::into).collect();
            option_paths(&line)
        };
        let share = "//nas/work/repo";
        for line in [
            &["ask", share][..],
            &["explain", share, "--seed", share],
            &["recall", "--query=//nas/work/repo", "--label", share],
        ] {
            assert!(paths(line).is_empty(), "{line:?}");
        }
        for line in [
            &["graph", "query", "x", "--graph", share][..],
            &["mcp", "--data-dir=//nas/work/repo"],
            &["--config", share, "ask", "x"],
            &["review", "--folder", share],
        ] {
            assert_eq!(paths(line), [share], "{line:?}");
        }
        for name in [
            "USERPROFILE",
            "HomeShare",
            "GRAPHICLE_OUT",
            "CLAUDE_PROJECT_DIR",
            "XDG_CONFIG_HOME",
            "Temp",
        ] {
            assert!(names_a_folder(name), "{name}");
        }
        for name in [
            "GRAPHICLE_CHANGED",
            "GRAPHICLE_CHANGED_JSON",
            "GIT_AUTHOR_NAME",
            "GIT_REFLOG_ACTION",
            "CLAUDE_FILE_PATHS",
        ] {
            assert!(!names_a_folder(name), "{name}");
        }
    }

    #[test]
    fn path_fields_of_stored_records_are_blanked() {
        let home = Home::of(Path::new("/work/repo/.graphicle"));
        let mut graph = json!({
            "nodes":[{"id":"a","label":"//h/s/a","source_file":"//h/s/a.py","definition_file":"b.py",
                "metadata":{"cpp_declaration_sites":[{"source_file":r"\\h\s\a.hpp"},{"source_file":"a.hpp"}]},
                "_cpp_reconcile_files":["//h/s/a.hpp","a.hpp"]}],
            "links":[{"source":"a","target":"a","source_file":"//h/s/a.py","target_file":"/work/x.py",
                "reverse_call":{"source_file":"//h/s/c.py","also_seen":[{"source_file":"//h/s/d.py"}]}}],
            "hyperedges":[{"id":"h","source_file":"//h/s/a.py"}],
            "graph":{"hyperedges":[{"id":"h","source_file":"//h/s/a.py"}]}
        });
        drop_remote_sources(&mut graph, &home);
        let node = &graph["nodes"][0];
        assert_eq!(node["source_file"], "");
        assert_eq!(node["definition_file"], "b.py");
        assert_eq!(node["label"], "//h/s/a", "text is no path");
        assert_eq!(node["_cpp_reconcile_files"], json!(["a.hpp"]));
        assert_eq!(graph["links"][0]["target_file"], "/work/x.py");
        let text = graph.to_string();
        assert_eq!(text.matches("//h/").count(), 1, "{text}");
        assert!(!text.contains(r"\\h"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn an_output_folder_linked_to_other_files_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (own, other) = (temp.path().join("own"), temp.path().join("other"));
        std::fs::create_dir_all(own.join("cache")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("manifest.json"), "{}").unwrap();
        std::fs::write(other.join("popup.html"), "").unwrap();
        let out = temp.path().join(".graphicle");
        for (target, usable) in [(&own, true), (&other, false)] {
            std::os::unix::fs::symlink(target, &out).unwrap();
            assert_eq!(check_output_folder(&out).is_ok(), usable, "{target:?}");
            std::fs::remove_file(&out).unwrap();
        }
        // Graphicle wrote there before.
        std::fs::write(other.join(".graphicle_root"), "").unwrap();
        std::os::unix::fs::symlink(&other, &out).unwrap();
        assert!(check_output_folder(&out).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_secret_file_has_its_name() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(".env"), "").unwrap();
        let link = temp.path().join("notes.md");
        std::os::unix::fs::symlink(".env", &link).unwrap();
        assert!(names_secret(&link));
        assert!(names_secret(&temp.path().join(".env")));
        assert!(!names_secret(&temp.path().join("other.md")));
    }

    /// The spellings Windows takes for another machine, as they reach the
    /// readers of stored paths: nothing is looked at, so each answers at once.
    #[cfg(windows)]
    #[test]
    fn stored_windows_paths_on_another_machine_are_not_looked_at() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join(".graphicle");
        std::fs::create_dir(&out).unwrap();
        let home = Home::of(&out);
        for path in [
            r"\\files.invalid\s\a.py",
            "//files.invalid/s/a.py",
            r"\\?\UNC\files.invalid\s\a.py",
            r"\\.\UNC\files.invalid\s\a.py",
            r"\\files.invalid@SSL@8443\DavWWWRoot\a.py",
        ] {
            let named = Path::new(path);
            assert!(!home.exists(named) && !home.is_file(named) && !home.is_dir(named));
            assert_eq!(home.resolved(named), named);
            std::fs::write(out.join(".graphicle_root"), path).unwrap();
            assert_eq!(recorded_root(&out), RecordedRoot::Elsewhere(path.into()));
            assert_eq!(
                crate::cli_commands::graph_root_for(&out.join("graph.json")),
                temp.path()
            );
        }
        let verbatim = std::fs::canonicalize(temp.path()).unwrap();
        assert!(home.is_dir(&verbatim), "{verbatim:?}");
    }
}
