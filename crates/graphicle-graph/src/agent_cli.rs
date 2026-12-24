//! Starting another agent program (Claude Code, OpenCode, Pi) from an empty
//! private folder.
//!
//! Such a program takes its project configuration from the folder it starts
//! in: hooks, helper commands, MCP servers and plugins, which are programs
//! too. Without a terminal it does not ask whether the folder is trusted.
//! Graphicle's working folder is usually the repository being indexed, so
//! the program starts elsewhere: in a new empty folder that only this user
//! can write to, below folders that no other user can write to and that hold
//! no project configuration of their own.
//!
//! Claude Code is also told to read the user's settings only
//! (`--setting-sources user`) and no MCP servers but the ones named on its
//! command line (`--strict-mcp-config`). A version whose `--help` does not
//! list an option is started without it; the empty folder does not depend on
//! either.
use crate::{llm_config::Environment, process};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

/// What an agent program takes as the configuration of a project, in the
/// folder it starts in or in one above it.
const PROJECT_FILES: [&str; 11] = [
    ".claude",
    ".mcp.json",
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    ".opencode",
    "opencode.json",
    "opencode.jsonc",
    ".pi",
    ".agents",
    ".git",
];
/// Variables that name the folder Graphicle was started for.
const PROJECT_ENV: [&str; 8] = [
    "OLDPWD",
    "CLAUDE_PROJECT_DIR",
    "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
];

/// An empty folder to start an agent program in, removed when dropped.
pub struct Place {
    dir: tempfile::TempDir,
    /// Whether nothing above the folder can configure the program: see
    /// [`stands_alone`].
    alone: bool,
}
impl Place {
    /// In the system's temporary folder where that is the user's own (macOS,
    /// Windows, or `TMPDIR`), else in the login session's folder or in
    /// `~/.graphicle-graph/run`: a shared `/tmp` is a folder in which every
    /// user of the computer can place a `.claude`.
    pub fn new() -> io::Result<Self> {
        let home = std::env::home_dir().filter(|home| home.is_absolute());
        let temporary = std::path::absolute(std::env::temp_dir())?;
        let mut places = vec![temporary.clone()];
        places.extend(
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute()),
        );
        if let Some(home) = &home {
            places.push(home.join(crate::paths::CONFIG_DIR).join("run"));
        }
        Self::among(&places, home.as_deref()).map_or_else(
            || {
                Ok(Self {
                    dir: new_folder(&temporary)?,
                    alone: false,
                })
            },
            Ok,
        )
    }
    fn among(places: &[PathBuf], home: Option<&Path>) -> Option<Self> {
        let own = home.map(|home| home.join(crate::paths::CONFIG_DIR).join("run"));
        places.iter().find_map(|place| {
            if own.as_ref() == Some(place) {
                fs::create_dir_all(place).ok()?;
            }
            if !stands_alone(place, home) {
                return None;
            }
            let dir = new_folder(place).ok()?;
            Some(Self { dir, alone: true })
        })
    }
    /// The folder, to take what a program wrote there.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
    /// Start `command` here. Call it after the command's own variables are
    /// set: the ones that name the folder Graphicle was started for go.
    pub fn enter(&self, command: &mut Command) {
        command.current_dir(self.dir.path());
        for name in PROJECT_ENV {
            command.env_remove(name);
        }
        command.env("PWD", self.dir.path());
        #[cfg(windows)]
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
}
fn new_folder(place: &Path) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("graphicle-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(place)
}
/// Whether no folder from `place` up can be written by another user of the
/// computer (Unix) or holds a project's configuration. What lies in the home
/// folder itself is the user's own.
fn stands_alone(place: &Path, home: Option<&Path>) -> bool {
    let Ok(place) = fs::canonicalize(place) else {
        return false;
    };
    let home = home.and_then(|home| fs::canonicalize(home).ok());
    place.ancestors().all(|folder| {
        only_ours(folder) && (home.as_deref() == Some(folder) || !holds_a_project(folder))
    })
}
fn holds_a_project(folder: &Path) -> bool {
    PROJECT_FILES
        .iter()
        .any(|name| fs::symlink_metadata(folder.join(name)).is_ok())
}
#[cfg(unix)]
fn only_ours(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (user, group) = (
        nix::unistd::Uid::effective().as_raw(),
        nix::unistd::Gid::effective().as_raw(),
    );
    fs::metadata(folder).is_ok_and(|m| {
        [0, user].contains(&m.uid())
            && m.mode() & 0o002 == 0
            && (m.mode() & 0o020 == 0 || [0, group].contains(&m.gid()))
    })
}
#[cfg(not(unix))]
fn only_ours(_folder: &Path) -> bool {
    true
}

/// Claude Code's command line, started as this module describes.
#[derive(Default)]
pub struct Claude {
    /// `--help` of each program asked so far.
    help: Mutex<HashMap<PathBuf, String>>,
}
impl Claude {
    /// `args` go to `executable` with the options above; `schema` follows as
    /// `--json-schema` where the program knows that option.
    pub fn run(
        &self,
        executable: &Path,
        env: &Environment,
        args: &[String],
        schema: Option<&str>,
        timeout: Duration,
        input: Option<Vec<u8>>,
    ) -> io::Result<process::Output> {
        // A `PATH` entry can be relative to the old folder.
        let executable = std::path::absolute(executable)?;
        let place = Place::new()?;
        let help = self.help(&executable, env, &place);
        let knows = |option: &str| help.contains(option);
        if !place.alone && !knows("--setting-sources") {
            return Err(io::Error::other(format!(
                "this version of Claude Code cannot be told to ignore project settings, and there is no private folder to start it in: update {}, or set TMPDIR to a folder that only you can write to",
                executable.display()
            )));
        }
        let named = |option: &str| {
            args.iter()
                .any(|a| a.split_once('=').map_or(a.as_str(), |(name, _)| name) == option)
        };
        let mut all: Vec<String> = vec![];
        if knows("--setting-sources") && !named("--setting-sources") {
            all.extend(["--setting-sources".into(), "user".into()]);
        }
        if knows("--strict-mcp-config") && !named("--strict-mcp-config") {
            all.push("--strict-mcp-config".into());
        }
        all.extend(absolute_paths(args, &std::env::current_dir()?));
        if let Some(schema) = schema.filter(|_| knows("--json-schema")) {
            all.extend(["--json-schema".into(), schema.into()]);
        }
        let mut command = Command::new(&executable);
        command.args(&all).envs(env);
        place.enter(&mut command);
        crate::llm_transport::no_window(&mut command);
        process::capture_with_input(&mut command, timeout, input)
    }
    fn help(&self, executable: &Path, env: &Environment, place: &Place) -> String {
        if let Some(text) = self
            .help
            .lock()
            .ok()
            .and_then(|known| known.get(executable).cloned())
        {
            return text;
        }
        let mut command = Command::new(executable);
        command.arg("--help").envs(env);
        place.enter(&mut command);
        crate::llm_transport::no_window(&mut command);
        let text = process::capture(&mut command, Duration::from_secs(30))
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        if let Ok(mut known) = self.help.lock() {
            known.insert(executable.into(), text.clone());
        }
        text
    }
}
/// `args` with the relative files and folders the user named in
/// `GRAPHICLE_CLAUDE_CLI_ARGS` resolved against `folder`, where Graphicle was
/// started: the program itself starts elsewhere.
fn absolute_paths(args: &[String], folder: &Path) -> Vec<String> {
    const TAKE_PATHS: [&str; 7] = [
        "--mcp-config",
        "--settings",
        "--add-dir",
        "--plugin-dir",
        "--agents",
        "--system-prompt-file",
        "--append-system-prompt-file",
    ];
    let absolute = |value: &str| {
        let text = value.trim_start();
        if text.is_empty() || text.starts_with(['{', '[', '~']) || Path::new(value).is_absolute() {
            value.to_owned()
        } else {
            folder.join(value).to_string_lossy().into_owned()
        }
    };
    let mut takes = false;
    args.iter()
        .map(|arg| {
            if !arg.starts_with('-') {
                return if takes { absolute(arg) } else { arg.clone() };
            }
            let option = arg.split_once('=');
            takes = option.is_none() && TAKE_PATHS.contains(&arg.as_str());
            match option {
                Some((name, value)) if TAKE_PATHS.contains(&name) => {
                    format!("{name}={}", absolute(value))
                }
                _ => arg.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_below_project_configuration_does_not_stand_alone() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let below = project.join("tmp");
        fs::create_dir_all(&below).unwrap();
        assert!(!holds_a_project(&project));
        for name in [".mcp.json", "CLAUDE.md"] {
            let file = project.join(name);
            fs::write(&file, "{}").unwrap();
            assert!(holds_a_project(&project), "{name}");
            assert!(!stands_alone(&below, None), "{name}");
            fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn a_place_is_new_and_empty() {
        let (one, two) = (Place::new().unwrap(), Place::new().unwrap());
        assert_ne!(one.dir.path(), two.dir.path());
        assert_eq!(fs::read_dir(one.dir.path()).unwrap().count(), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = one.dir.path().metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_others_can_write_to_does_not_stand_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        let below = shared.join("mine");
        fs::create_dir_all(&below).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(only_ours(&below));
        assert!(!only_ours(&shared));
        assert!(!stands_alone(&below, None));
        assert!(Place::among(&[below], None).is_none());
    }

    #[test]
    fn paths_the_user_named_are_resolved_where_graphicle_was_started() {
        let folder = std::env::temp_dir();
        let absolute = |name: &str| folder.join(name).to_string_lossy().into_owned();
        let there = absolute("there.json");
        let args = [
            "--mcp-config",
            "mcp.json",
            r#"{"mcpServers":{}}"#,
            &there,
            "--model",
            "opus",
            "--settings=own.json",
            "--append-system-prompt",
            "a word",
        ]
        .map(String::from);
        assert_eq!(
            absolute_paths(&args, &folder),
            [
                "--mcp-config",
                &absolute("mcp.json"),
                r#"{"mcpServers":{}}"#,
                &there,
                "--model",
                "opus",
                &format!("--settings={}", absolute("own.json")),
                "--append-system-prompt",
                "a word",
            ]
        );
    }
}
