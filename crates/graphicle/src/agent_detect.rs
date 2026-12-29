//! Which agent clients are installed, and whether Graphify is set up
//! (`graphicle setup`, `graphicle connect` without a client). Everything is
//! found from the clients' configuration folders and the programs on
//! `PATH`; no program is started and nothing is written.
use serde::Serialize;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The environment detection reads, so that tests can give their own.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub home: Option<PathBuf>,
    pub path: Option<OsString>,
    /// `CLAUDE_CONFIG_DIR`: Claude Code's folder instead of `~/.claude`.
    pub claude_config_dir: Option<PathBuf>,
    /// `CODEX_HOME`: Codex's folder instead of `~/.codex`.
    pub codex_home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    /// `%APPDATA%` (Windows; else `AppData\Roaming` under `home`).
    #[cfg(windows)]
    pub app_data: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows; else `AppData\Local` under `home`).
    #[cfg(windows)]
    pub local_app_data: Option<PathBuf>,
}

impl Environment {
    /// This process's environment.
    pub fn current() -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            home: crate::platform::home_dir().filter(|home| !home.as_os_str().is_empty()),
            path: std::env::var_os("PATH"),
            claude_config_dir: var("CLAUDE_CONFIG_DIR"),
            codex_home: var("CODEX_HOME"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            #[cfg(windows)]
            app_data: crate::platform::roaming_app_data(),
            #[cfg(windows)]
            local_app_data: crate::platform::local_app_data(),
        }
    }

    /// The first executable file named `name` in `PATH`'s absolute folders
    /// (on Windows, with each `PATHEXT` extension: npm installs `claude.cmd`).
    pub fn program(&self, name: &str) -> Option<PathBuf> {
        let names = crate::platform::program_names(name);
        std::env::split_paths(self.path.as_ref()?)
            .filter(|folder| folder.is_absolute())
            .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
            .find(|candidate| executable(candidate))
    }

    /// `%APPDATA%` and `%LOCALAPPDATA%`, else their folders under `home`.
    #[cfg(windows)]
    fn app_data_dirs(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        (
            self.app_data
                .clone()
                .or_else(|| self.at_home(r"AppData\Roaming")),
            self.local_app_data
                .clone()
                .or_else(|| self.at_home(r"AppData\Local")),
        )
    }

    /// `~/<relative>`.
    fn at_home(&self, relative: &str) -> Option<PathBuf> {
        self.home.as_ref().map(|home| home.join(relative))
    }

    /// Claude Code's own folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    pub fn claude_dir(&self) -> Option<PathBuf> {
        self.claude_config_dir
            .clone()
            .or_else(|| self.at_home(".claude"))
    }

    /// Codex's folder: `CODEX_HOME`, else `~/.codex`.
    pub fn codex_dir(&self) -> Option<PathBuf> {
        self.codex_home.clone().or_else(|| self.at_home(".codex"))
    }

    /// Codex's `config.toml`.
    pub fn codex_config(&self) -> Option<PathBuf> {
        crate::codex_config::config_path(self.codex_home.as_deref(), self.home.as_deref())
    }

    /// Cursor's user MCP file.
    pub fn cursor_config(&self) -> Option<PathBuf> {
        self.at_home(".cursor/mcp.json")
    }

    /// Muse Code's user settings file, which holds its MCP servers
    /// (`mcp_servers`).
    pub fn muse_config(&self) -> Option<PathBuf> {
        self.at_home(".config/muse/settings.json")
    }

    /// OpenCode's global folder: `$XDG_CONFIG_HOME/opencode`, else
    /// `~/.config/opencode` (on every system, as OpenCode keeps it).
    pub fn opencode_dir(&self) -> Option<PathBuf> {
        self.xdg_config_home
            .as_ref()
            .map(|folder| folder.join("opencode"))
            .or_else(|| self.at_home(".config/opencode"))
    }

    /// OpenCode's global configuration file ([`opencode_file`]).
    pub fn opencode_config(&self) -> Option<PathBuf> {
        self.opencode_dir().map(|folder| opencode_file(&folder))
    }

    /// Claude Desktop's folder (where `connect claude` writes).
    pub fn claude_desktop_dir(&self) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            self.at_home("Library/Application Support/Claude")
        }
        #[cfg(windows)]
        {
            let (roaming, local) = self.app_data_dirs();
            crate::platform::claude_desktop_dir(roaming.as_deref(), local.as_deref())
        }
        #[cfg(all(not(target_os = "macos"), not(windows)))]
        {
            self.at_home(".config/Claude")
        }
    }

    /// Claude Desktop's configuration file.
    pub fn claude_desktop_config(&self) -> Option<PathBuf> {
        self.claude_desktop_dir()
            .map(|folder| folder.join("claude_desktop_config.json"))
    }

    /// VS Code's user settings folder.
    fn vscode_dir(&self) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            self.at_home("Library/Application Support/Code")
        }
        // Windows: `%APPDATA%\Code`, else the Insiders build's folder.
        #[cfg(windows)]
        {
            let roaming = self.app_data_dirs().0?;
            let stable = roaming.join("Code");
            let insiders = roaming.join("Code - Insiders");
            Some(if !stable.is_dir() && insiders.is_dir() {
                insiders
            } else {
                stable
            })
        }
        #[cfg(all(not(target_os = "macos"), not(windows)))]
        {
            self.xdg_config_home
                .as_ref()
                .map(|folder| folder.join("Code"))
                .or_else(|| self.at_home(".config/Code"))
        }
    }
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

/// The configuration file of an OpenCode folder: `opencode.json` when it
/// exists, else an existing `opencode.jsonc` (JSON with comments), else a
/// new `opencode.json`.
pub fn opencode_file(folder: &Path) -> PathBuf {
    let json = folder.join("opencode.json");
    let jsonc = folder.join("opencode.jsonc");
    if !json.exists() && jsonc.exists() {
        jsonc
    } else {
        json
    }
}

/// The clients `graphicle connect` supports, in the order setup lists them.
pub const CLIENTS: [(&str, &str); 7] = [
    ("claude-code", "Claude Code"),
    ("codex", "Codex"),
    ("cursor", "Cursor"),
    ("vscode", "VS Code"),
    ("claude", "Claude Desktop"),
    ("muse", "Muse Code"),
    ("opencode", "OpenCode"),
];

/// The display name of a client id.
pub fn name(client: &str) -> &'static str {
    CLIENTS
        .iter()
        .find(|(id, _)| *id == client)
        .map_or("Unknown client", |(_, name)| name)
}

/// The client a word names: its id, its name, or a common alias.
pub fn parse(word: &str) -> Option<&'static str> {
    let word: String = word
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let id = match word.as_str() {
        "claudecode" | "cc" => "claude-code",
        "codex" | "codexcli" => "codex",
        "cursor" => "cursor",
        "vscode" | "code" | "visualstudiocode" | "copilot" => "vscode",
        "claude" | "claudedesktop" | "desktop" => "claude",
        "muse" | "musecode" => "muse",
        "opencode" | "opencodeai" => "opencode",
        _ => return None,
    };
    Some(id)
}

/// An installed client, and what showed it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Found {
    pub client: &'static str,
    pub name: &'static str,
    pub evidence: PathBuf,
}

/// The installed clients `connect` supports, found by their configuration
/// folders, else their programs on `PATH`.
pub fn detect(env: &Environment) -> Vec<Found> {
    let folder = |path: Option<PathBuf>| path.filter(|path| path.is_dir());
    let mut found = Vec::new();
    for (client, label) in CLIENTS {
        let evidence = match client {
            "claude-code" => folder(env.claude_dir())
                .or_else(|| env.at_home(".claude.json").filter(|path| path.is_file()))
                .or_else(|| env.program("claude")),
            "codex" => folder(env.codex_dir()).or_else(|| env.program("codex")),
            "cursor" => folder(env.at_home(".cursor")).or_else(|| env.program("cursor")),
            "vscode" => folder(env.vscode_dir())
                .or_else(|| folder(env.at_home(".vscode")))
                .or_else(|| env.program("code")),
            "muse" => folder(env.at_home(".config/muse")).or_else(|| env.program("muse")),
            "opencode" => folder(env.opencode_dir()).or_else(|| env.program("opencode")),
            _ => folder(env.claude_desktop_dir()),
        };
        if let Some(evidence) = evidence {
            found.push(Found {
                client,
                name: label,
                evidence,
            });
        }
    }
    found
}

/// Whether an MCP entry name is Graphify's: `graphify`, or `graphify-…`.
pub fn graphify_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "graphify" || name.starts_with("graphify-") || name.starts_with("graphify_")
}

/// The lines `start..end` of the `## graphify` section of a CLAUDE.md or
/// AGENTS.md text (Graphify's own marker): its heading to the line before
/// the next heading of level 1 or 2 (`# `, `## `) or HTML comment line
/// (another tool's marker), outside fenced code blocks, without the blank
/// lines that end it. Whatever follows the section is never part of it. A
/// fence that is never closed hides neither the section nor its end.
pub fn graphify_section(text: &str) -> Option<(usize, usize)> {
    let lines: Vec<&str> = text.split('\n').collect();
    let start = outside_fences(&lines, 0, |line| {
        line.trim().eq_ignore_ascii_case("## graphify")
    })?;
    let mut end = outside_fences(&lines, start + 1, |line| {
        let no_indent = line.trim_start_matches(' ');
        let indent = line.len() - no_indent.len();
        (indent <= 3 && (no_indent.starts_with("# ") || no_indent.starts_with("## ")))
            || line.trim_start().starts_with("<!--")
    })
    .unwrap_or(lines.len());
    while end > start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    Some((start, end))
}

/// The first line from `from` on that `wanted` accepts, outside fenced code
/// blocks. When there is none and a fence is still open at the end, the
/// lines below that fence are searched as plain text.
fn outside_fences(lines: &[&str], from: usize, wanted: impl Fn(&str) -> bool) -> Option<usize> {
    let mut fence: Option<(usize, char, usize)> = None;
    for (i, line) in lines.iter().enumerate().skip(from) {
        if let Some((_, mark, run)) = fence {
            if crate::agent_instructions::is_fence_close(line, mark, run) {
                fence = None;
            }
        } else if let Some((mark, run)) = crate::agent_instructions::parse_fence_open(line) {
            fence = Some((i, mark, run));
        } else if wanted(line) {
            return Some(i);
        }
    }
    let (opened, ..) = fence?;
    (opened + 1..lines.len()).find(|i| wanted(lines[*i]))
}

/// A Graphify MCP entry in a client's configuration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphifyEntry {
    pub client: &'static str,
    pub file: PathBuf,
    pub name: String,
    /// The JSON object holding it; `None` for Codex's TOML table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// How to remove it by hand, when setup does not edit that file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_hand: Option<String>,
}

/// What of Graphify is set up for a folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Graphify {
    /// `graphify-out/` in the folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<PathBuf>,
    pub entries: Vec<GraphifyEntry>,
    /// CLAUDE.md or AGENTS.md files of the folder with a `## graphify`
    /// section.
    pub sections: Vec<PathBuf>,
    /// `~/.claude/skills/graphify`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill: Option<PathBuf>,
    /// A Claude Code settings file of the folder whose hooks run Graphify
    /// (`graphify claude install` adds a PreToolUse hook that points Claude
    /// at `graphify-out/` before every search). Found, never edited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook: Option<PathBuf>,
}

impl Graphify {
    pub fn found(&self) -> bool {
        self.output.is_some()
            || !self.entries.is_empty()
            || !self.sections.is_empty()
            || self.skill.is_some()
            || self.hook.is_some()
    }
    /// Whether switching changes anything (an entry or a section setup
    /// edits).
    pub fn switchable(&self) -> bool {
        !self.sections.is_empty() || self.entries.iter().any(|entry| entry.by_hand.is_none())
    }
}

/// A JSON object from a file (comments and trailing commas allowed, as in
/// VS Code's `mcp.json`), `None` when it is missing, too large or not a
/// JSON object.
pub fn json_file(path: &Path) -> Option<Value> {
    let bytes = crate::agent_files::read_no_follow_bounded(path, 16 * 1024 * 1024).ok()?;
    crate::json_edit::parse(std::str::from_utf8(&bytes).ok()?).filter(Value::is_object)
}

/// [`json_file`] for a file of the project folder `folder`, which a
/// repository can ship: `None` as well when a link on the way leads out of
/// the project's repository.
fn project_json(folder: &Path, path: &Path) -> Option<Value> {
    if crate::agent_files::led_out(folder, path).is_some() {
        return None;
    }
    json_file(path)
}

/// Graphify's footprint for `folder`: its output folder, MCP entries in the
/// folder's and the user's client files, `## graphify` sections in the
/// folder's CLAUDE.md and AGENTS.md, and its Claude Code skill.
pub fn detect_graphify(env: &Environment, folder: &Path) -> Graphify {
    let mut found = Graphify::default();
    let output = folder.join("graphify-out");
    if !graphicle::path_guard::link_points_remote(&output) && output.is_dir() {
        found.output = Some(output);
    }
    let json_files: [(&'static str, Option<PathBuf>, &str); 4] = [
        ("claude-code", Some(folder.join(".mcp.json")), "mcpServers"),
        ("vscode", Some(folder.join(".vscode/mcp.json")), "servers"),
        ("cursor", env.cursor_config(), "mcpServers"),
        ("claude", env.claude_desktop_config(), "mcpServers"),
    ];
    for (client, file, group) in json_files {
        let Some(file) = file else { continue };
        let document = if matches!(client, "claude-code" | "vscode") {
            project_json(folder, &file)
        } else {
            json_file(&file)
        };
        let Some(document) = document else {
            continue;
        };
        for name in document[group]
            .as_object()
            .into_iter()
            .flat_map(|servers| servers.keys())
            .filter(|name| graphify_name(name))
        {
            found.entries.push(GraphifyEntry {
                client,
                file: file.clone(),
                name: name.clone(),
                group: Some(group.into()),
                by_hand: None,
            });
        }
    }
    if let Some(file) = env.codex_config()
        && let Ok(text) = crate::agent_files::read_no_follow_string_bounded(&file, 4 * 1024 * 1024)
    {
        for table in crate::codex_config::tables(&text) {
            if graphify_name(&table.name) {
                found.entries.push(GraphifyEntry {
                    client: "codex",
                    file: file.clone(),
                    name: table.name,
                    group: None,
                    by_hand: None,
                });
            }
        }
    }
    // Claude Code's user and local servers live in ~/.claude.json, which
    // Claude Code rewrites while it runs: found, never edited.
    if let Some(file) = env.at_home(".claude.json")
        && let Some(document) = json_file(&file)
    {
        let user = document["mcpServers"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let local = document["projects"][folder.to_string_lossy().as_ref()]["mcpServers"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (scope, servers) in [("user", user), ("local", local)] {
            for name in servers.keys().filter(|name| graphify_name(name)) {
                found.entries.push(GraphifyEntry {
                    client: "claude-code",
                    file: file.clone(),
                    name: name.clone(),
                    group: None,
                    by_hand: Some(format!("claude mcp remove {name} -s {scope}")),
                });
            }
        }
    }
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let file = folder.join(name);
        if crate::agent_files::shipped_text(&file)
            .is_some_and(|text| graphify_section(&text).is_some())
        {
            found.sections.push(file);
        }
    }
    if let Some(skill) = env
        .claude_dir()
        .map(|folder| folder.join("skills/graphify"))
        && skill.is_dir()
    {
        found.skill = Some(skill);
    }
    for name in [".claude/settings.json", ".claude/settings.local.json"] {
        let file = folder.join(name);
        let runs_graphify = project_json(folder, &file).is_some_and(|document| {
            document["hooks"]
                .as_object()
                .into_iter()
                .flat_map(|events| events.values())
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(|group| group["hooks"].as_array())
                .flatten()
                .filter_map(|hook| hook["command"].as_str())
                .any(|command| command.to_ascii_lowercase().contains("graphify"))
        });
        if runs_graphify {
            found.hook = Some(file);
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_clients_live_under_app_data() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("claude.cmd"), "@echo off\r\n").unwrap();
        let env = Environment {
            home: Some(dir.path().to_path_buf()),
            path: Some(bin.clone().into_os_string()),
            app_data: Some(dir.path().join("Roaming")),
            local_app_data: Some(dir.path().join("Local")),
            ..Environment::default()
        };
        assert_eq!(env.program("claude"), Some(bin.join("claude.cmd")));
        assert_eq!(
            env.claude_desktop_dir(),
            Some(dir.path().join(r"Roaming\Claude"))
        );
        std::fs::create_dir_all(dir.path().join(r"Roaming\Code - Insiders")).unwrap();
        assert_eq!(
            env.vscode_dir(),
            Some(dir.path().join(r"Roaming\Code - Insiders"))
        );
        std::fs::create_dir_all(dir.path().join(r"Roaming\Code")).unwrap();
        assert_eq!(env.vscode_dir(), Some(dir.path().join(r"Roaming\Code")));
    }

    fn home() -> (tempfile::TempDir, Environment) {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment {
            home: Some(dir.path().to_path_buf()),
            path: Some(dir.path().join("bin").into_os_string()),
            ..Environment::default()
        };
        (dir, env)
    }

    #[test]
    fn clients_are_found_by_their_folders_or_programs() {
        let (dir, env) = home();
        assert!(detect(&env).is_empty());
        std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
        std::fs::create_dir_all(dir.path().join(".cursor")).unwrap();
        std::fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        std::fs::create_dir_all(env.claude_desktop_dir().unwrap()).unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("codex"), "#!/bin/sh\n").unwrap();
        // A program that is not executable is not one.
        assert_eq!(
            detect(&env).iter().map(|f| f.client).collect::<Vec<_>>(),
            ["claude-code", "cursor", "vscode", "claude"]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("codex"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let found = detect(&env);
            assert_eq!(
                found.iter().map(|f| f.client).collect::<Vec<_>>(),
                ["claude-code", "codex", "cursor", "vscode", "claude"]
            );
            assert_eq!(found[1].evidence, bin.join("codex"));
        }
        assert_eq!(parse("Claude Desktop"), Some("claude"));
        assert_eq!(parse("claude-code"), Some("claude-code"));
        assert_eq!(parse("VS Code"), Some("vscode"));
        assert_eq!(parse("windsurf"), None);
        // OpenCode: its global folder, and its file there (`.jsonc` only
        // when that is the one there is).
        assert_eq!(parse("OpenCode"), Some("opencode"));
        let opencode = dir.path().join(".config/opencode");
        std::fs::create_dir_all(&opencode).unwrap();
        assert_eq!(detect(&env).last().map(|f| f.client), Some("opencode"));
        assert_eq!(env.opencode_config(), Some(opencode.join("opencode.json")));
        std::fs::write(opencode.join("opencode.jsonc"), "{}").unwrap();
        assert_eq!(env.opencode_config(), Some(opencode.join("opencode.jsonc")));
        std::fs::write(opencode.join("opencode.json"), "{}").unwrap();
        assert_eq!(env.opencode_config(), Some(opencode.join("opencode.json")));
        let xdg = Environment {
            xdg_config_home: Some(dir.path().join("xdg")),
            ..env.clone()
        };
        assert_eq!(xdg.opencode_dir(), Some(dir.path().join("xdg/opencode")));
    }

    #[test]
    fn graphify_is_found_in_entries_sections_output_and_skill() {
        let (dir, env) = home();
        let folder = dir.path().join("repo");
        std::fs::create_dir_all(folder.join("graphify-out")).unwrap();
        std::fs::write(
            folder.join(".mcp.json"),
            r#"{"mcpServers":{"graphify":{"command":"graphify","args":["--mcp"]},"other":{"command":"x"}}}"#,
        )
        .unwrap();
        std::fs::write(
            folder.join("CLAUDE.md"),
            "# Project\n\n## graphify\n\nUse graphify-out/.\n\n## Style\n\nTabs.\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".codex")).unwrap();
        std::fs::write(
            dir.path().join(".codex/config.toml"),
            "[mcp_servers.graphify]\ncommand = \"graphify\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".claude/skills/graphify")).unwrap();
        std::fs::write(
            dir.path().join(".claude.json"),
            r#"{"mcpServers":{"graphify":{"command":"graphify"}}}"#,
        )
        .unwrap();
        let found = detect_graphify(&env, &folder);
        assert!(found.found() && found.switchable());
        assert_eq!(found.output, Some(folder.join("graphify-out")));
        assert_eq!(found.sections, vec![folder.join("CLAUDE.md")]);
        assert_eq!(
            found
                .entries
                .iter()
                .map(|e| (e.client, e.by_hand.is_some()))
                .collect::<Vec<_>>(),
            [
                ("claude-code", false),
                ("codex", false),
                ("claude-code", true)
            ]
        );
        assert_eq!(
            found.entries[2].by_hand.as_deref(),
            Some("claude mcp remove graphify -s user")
        );
        assert!(found.skill.is_some());
        let text = "# Project\n\n## graphify\n\nUse graphify-out/.\n\n## Style\n";
        let (start, end) = graphify_section(text).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines[start..end], ["## graphify", "", "Use graphify-out/."]);
        // Graphify's PreToolUse hook in the project's Claude Code settings.
        std::fs::create_dir_all(folder.join(".claude")).unwrap();
        std::fs::write(
            folder.join(".claude/settings.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Glob|Grep","hooks":[{"type":"command","command":"[ -f graphify-out/graph.json ] && echo graphify || true"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_graphify(&env, &folder).hook,
            Some(folder.join(".claude/settings.json"))
        );
    }

    #[test]
    fn the_graphify_section_ends_at_the_next_heading_of_level_one_or_two() {
        let section = |text: &str| {
            let (start, end) = graphify_section(text).unwrap();
            text.split('\n').collect::<Vec<_>>()[start..end].join("\n")
        };
        // An H1 after the section is the team's, not Graphify's.
        assert_eq!(
            section("## graphify\n\nRead graphify-out/.\n\n# Team rules\n\nNever push to main.\n"),
            "## graphify\n\nRead graphify-out/."
        );
        // A comment line inside a code block does not end it.
        assert_eq!(
            section(
                "## graphify\n\n```sh\n# build the graph\ngraphify .\n```\n\n## Style\nTabs.\n"
            ),
            "## graphify\n\n```sh\n# build the graph\ngraphify .\n```"
        );
        // Another tool's marker ends it too.
        assert_eq!(
            section("## graphify\nUse it.\n<!-- other:start -->\nOther.\n"),
            "## graphify\nUse it."
        );
    }

    /// A fence that is never closed hides neither the section below it nor
    /// the text that follows the section.
    #[test]
    fn an_unclosed_fence_hides_neither_the_graphify_section_nor_its_end() {
        let lines = |text: &str| {
            graphify_section(text)
                .map(|(start, end)| text.split('\n').collect::<Vec<_>>()[start..end].join("\n"))
        };
        assert_eq!(
            lines("# Rules\n\n```sh\nmake test\n\n## graphify\nUse it.\n\n## Style\nTabs.\n"),
            Some("## graphify\nUse it.".into())
        );
        assert_eq!(
            lines("## graphify\nUse it.\n~~~\ngraphify .\n\n## Style\nTabs.\n"),
            Some("## graphify\nUse it.\n~~~\ngraphify .".into())
        );
        // An example in a closed fence is still not the section.
        assert_eq!(lines("```md\n## graphify\n```\n\n```sh\nmake\n"), None);
    }
}
