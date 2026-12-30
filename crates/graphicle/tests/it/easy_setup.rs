//! `graphicle setup`, `connect` without a client, `disconnect` and
//! `uninstall`, run as the program with a temporary
//! HOME holding fake Claude Code, Codex, Cursor, VS Code and Claude Desktop
//! folders, each with one unrelated server entry, and a fixture Git
//! repository. No client program is on `PATH`, so Codex's entry is written
//! into its `config.toml` directly.
use graphicle_runtime::platform::CanonicalExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

/// An unrelated MCP server, in every client file.
fn other() -> Value {
    json!({"command":"/usr/local/bin/other-server","args":["--stdio"]})
}

struct Machine {
    _dir: TempDir,
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    repo: PathBuf,
    bin: PathBuf,
}

impl Machine {
    /// A home, a data folder and a committed repository `work/app`.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonical().unwrap();
        let machine = Self {
            home: root.join("home"),
            data: root.join("data"),
            repo: root.join("work").join("app"),
            bin: root.join("bin"),
            root,
            _dir: dir,
        };
        for folder in [&machine.home, &machine.repo, &machine.bin] {
            std::fs::create_dir_all(folder).unwrap();
        }
        write(
            &machine.repo.join("src/billing.py"),
            "from money import cents\n\n\ndef settle_invoice(total, tax):\n    \"\"\"Settle an invoice with its tax.\"\"\"\n    return cents(total + tax)\n",
        );
        write(
            &machine.repo.join("src/money.py"),
            "def cents(value):\n    return round(value * 100) / 100\n",
        );
        write(
            &machine.repo.join("README.md"),
            "# App\n\nBilling settles invoices monthly.\n",
        );
        machine.git(&machine.repo, &["init", "-q"]);
        machine.git(&machine.repo, &["add", "."]);
        machine.git(&machine.repo, &["commit", "-q", "-m", "first"]);
        machine
    }

    /// The environment every child gets: this machine's home, no client
    /// program on `PATH`, no system or user Git configuration.
    fn environment(&self, command: &mut Command) {
        crate::child_env::isolate(command, &self.home, &[&self.bin], "/usr/bin:/bin")
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("TMPDIR", std::env::temp_dir());
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        self.environment(&mut command);
        command.current_dir(cwd).args(args);
        let output = output(command);
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// `graphicle --data-dir <data> <args>` in `cwd`.
    fn run(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        self.environment(&mut command);
        command
            .current_dir(cwd)
            .arg("--data-dir")
            .arg(&self.data)
            .args(args);
        output(command)
    }

    /// [`Machine::run`] in `cwd` with `input` on standard input.
    fn run_with_input(&self, cwd: &Path, args: &[&str], input: &str) -> Output {
        use std::io::Write;
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        self.environment(&mut command);
        command
            .current_dir(cwd)
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// [`Machine::run`] in the repository, which must succeed; its JSON.
    fn graphicle(&self, args: &[&str]) -> Value {
        self.graphicle_in(&self.repo, args)
    }

    fn graphicle_in(&self, cwd: &Path, args: &[&str]) -> Value {
        let output = self.run(cwd, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "{args:?} printed no JSON: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }

    /// Claude Desktop's folder on this platform.
    fn desktop(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Application Support/Claude")
        } else if cfg!(windows) {
            // `%APPDATA%\Claude`; child_env::home points APPDATA here.
            self.home.join("AppData").join("Roaming").join("Claude")
        } else {
            self.home.join(".config/Claude")
        }
    }

    /// The clients' own folders in the home.
    fn client_folders(&self) -> Vec<PathBuf> {
        vec![
            self.home.join(".claude"),
            self.home.join(".codex"),
            self.home.join(".cursor"),
            self.home.join(".vscode"),
            self.desktop(),
        ]
    }

    /// Every client installed, each file with one unrelated server, a
    /// CLAUDE.md and a post-commit hook of the repository's own.
    fn install_clients(&self) {
        std::fs::create_dir_all(self.home.join(".claude")).unwrap();
        std::fs::create_dir_all(self.home.join(".vscode")).unwrap();
        write(
            &self.repo.join(".mcp.json"),
            &json!({"mcpServers":{"other":other()}}).to_string(),
        );
        write(
            &self.repo.join(".claude/settings.local.json"),
            "{\n  \"permissions\": {\"allow\": [\"Bash(ls)\"]},\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"echo other\"}]}]}\n}\n",
        );
        write(
            &self.home.join(".codex/config.toml"),
            "model = \"o4-mini\"\n\n# My other server.\n[mcp_servers.other]\ncommand = \"/usr/local/bin/other-server\"\nargs = [\"--stdio\"]\n",
        );
        write(
            &self.home.join(".codex/hooks.json"),
            &json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo codex-other"}]}]}})
                .to_string(),
        );
        write(
            &self.home.join(".cursor/mcp.json"),
            &serde_json::to_string_pretty(&json!({"mcpServers":{"other":other()}})).unwrap(),
        );
        write(
            &self.repo.join(".vscode/mcp.json"),
            &json!({"servers":{"other":{"type":"stdio","command":"/usr/local/bin/other-server"}}})
                .to_string(),
        );
        write(
            &self.desktop().join("claude_desktop_config.json"),
            &json!({"mcpServers":{"other":other()},"globalShortcut":""}).to_string(),
        );
        write(
            &self.repo.join("CLAUDE.md"),
            "# App\n\nRun the tests with make test.\n",
        );
        let hook = self.repo.join(".git/hooks/post-commit");
        write(&hook, "#!/bin/sh\necho mine\n");
        set_mode(&hook, 0o755);
    }

    /// Every file of the repository (Git's objects aside) and of the
    /// clients' folders, with its mode.
    fn files(&self) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
        let mut files = tree(&self.repo);
        for folder in self.client_folders() {
            files.extend(tree(&folder));
        }
        files
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) {}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}
#[cfg(not(unix))]
fn mode(_: &Path) -> u32 {
    0
}

/// Every file under `root` (Git's object store left out), with its bytes
/// and mode.
fn tree(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    let mut files = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.ends_with(".git/objects") || path.ends_with(".git/logs") {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
            } else {
                files.insert(path.clone(), (std::fs::read(&path).unwrap(), mode(&path)));
            }
        }
    }
    files
}

fn output(mut command: Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::fork_guard::spawn(&mut command)
        .unwrap()
        .wait_with_output()
        .unwrap()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn states(report: &Value, list: &str, key: &str) -> Vec<(String, String)> {
    report[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item[key].as_str().unwrap_or_default().to_string(),
                item["state"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// The owner's end-to-end check: setup with every client installed, twice
/// (the second run changes nothing), then `disconnect --all` leaves every
/// file of the repository and of the clients' folders as it was before.
#[test]
fn setup_connects_every_client_once_and_disconnect_restores_every_file() {
    let m = Machine::new();
    m.install_clients();
    let before = m.files();

    let first = m.graphicle(&["setup", "--yes"]);
    let project = &first["project"];
    assert_eq!(project["folder"], json!(m.repo), "{first:#}");
    assert_eq!(project["graph"]["status"], "built", "{first:#}");
    assert!(project["symbols"].as_u64().unwrap_or(0) >= 2, "{first:#}");
    assert_eq!(project["git"], true);
    let id = project["id"].as_str().unwrap().to_string();
    let added = |client: &str| (client.to_string(), "added".to_string());
    assert_eq!(
        states(&first, "clients", "client"),
        [
            added("claude-code"),
            added("codex"),
            added("cursor"),
            added("vscode"),
            added("claude")
        ],
        "{first:#}"
    );
    // Each client file keeps its own server beside Graphicle's.
    let claude_code = read_json(&m.repo.join(".mcp.json"));
    assert_eq!(claude_code["mcpServers"]["other"], other());
    // The one MCP server: Claude Code gets its five essential tools; the
    // other clients, the whole server, where the agent may propose memory
    // drafts for review.
    let args = &claude_code["mcpServers"]["graphicle"]["args"];
    assert_eq!(
        args.as_array().unwrap()[args.as_array().unwrap().len() - 5..],
        [
            json!("mcp"),
            json!("--project"),
            json!("."),
            json!("--tools"),
            json!("essentials")
        ],
        "{claude_code:#}"
    );
    assert_eq!(first["clients"][0]["tools"], "essentials", "{first:#}");
    let vscode = read_json(&m.repo.join(".vscode/mcp.json"));
    assert_eq!(vscode["servers"]["graphicle"]["type"], "stdio");
    assert!(vscode["servers"].get("other").is_some());
    assert_eq!(
        vscode["servers"]["graphicle"]["args"]
            .as_array()
            .unwrap()
            .last(),
        Some(&json!("--allow-learning")),
        "{vscode:#}"
    );
    for file in [
        m.home.join(".cursor/mcp.json"),
        m.desktop().join("claude_desktop_config.json"),
    ] {
        let document = read_json(&file);
        assert_eq!(document["mcpServers"]["other"], other(), "{document:#}");
        let entry = &document["mcpServers"]["graphicle-app"];
        assert!(entry["args"].to_string().contains(&id), "{document:#}");
    }
    let codex = std::fs::read_to_string(m.home.join(".codex/config.toml")).unwrap();
    let tables = graphicle_runtime::codex_config::tables(&codex);
    assert_eq!(
        tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["other", "graphicle-app"],
        "{codex}"
    );
    assert!(tables[1].args.as_ref().unwrap().contains(&id), "{codex}");
    assert!(codex.starts_with("model = \"o4-mini\"\n\n# My other server.\n"));
    // Capture hooks for Claude Code and Codex, beside the existing ones.
    let settings = read_json(&m.repo.join(".claude/settings.local.json"));
    assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
    assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert!(settings["hooks"].get("SessionStart").is_some());
    // No guard hooks unless asked for (--guards), and no prompt hook
    // (--prompt-context).
    assert!(
        settings["hooks"].get("PreToolUse").is_none(),
        "{settings:#}"
    );
    assert!(first["clients"][0].get("guard").is_none(), "{first:#}");
    assert!(
        settings["hooks"].get("UserPromptSubmit").is_none(),
        "{settings:#}"
    );
    assert!(first.get("prompt_context").is_none(), "{first:#}");
    let codex_hooks = read_json(&m.home.join(".codex/hooks.json"));
    assert_eq!(codex_hooks["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(first["capture"]["state"], "on", "{first:#}");
    // Other agents than Claude Code are connected: AGENTS.md is created
    // (--yes); CLAUDE.md, which exists, gets the section after its own text.
    let section = graphicle_runtime::agent_instructions::section();
    assert_eq!(
        std::fs::read_to_string(m.repo.join("AGENTS.md")).unwrap(),
        format!("{section}\n")
    );
    assert_eq!(
        std::fs::read_to_string(m.repo.join("CLAUDE.md")).unwrap(),
        format!("# App\n\nRun the tests with make test.\n\n{section}\n")
    );
    // Freshness hooks: the repository's own post-commit keeps its line.
    let hooks = m.repo.join(".git/hooks");
    let post_commit = std::fs::read_to_string(hooks.join("post-commit")).unwrap();
    assert!(
        post_commit.starts_with(&format!(
            "#!/bin/sh\necho mine\n\n# graphicle-sync-start {}\n",
            m.repo.display()
        )),
        "{post_commit}"
    );
    assert!(post_commit.contains(" --quiet </dev/null >/dev/null 2>&1 &\n"));
    for name in ["post-merge", "post-checkout"] {
        let text = std::fs::read_to_string(hooks.join(name)).unwrap();
        assert!(
            text.starts_with("#!/bin/sh\n# graphicle-sync-start "),
            "{text}"
        );
        assert_eq!(mode(&hooks.join(name)), if cfg!(unix) { 0o755 } else { 0 });
    }
    // Every file changed is listed, and each one that existed was backed
    // up first.
    let changed: Vec<PathBuf> = first["files_changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| PathBuf::from(file.as_str().unwrap()))
        .collect();
    let mut expected = vec![
        m.repo.join(".mcp.json"),
        m.repo.join(".claude/settings.local.json"),
        m.home.join(".codex/config.toml"),
        m.home.join(".codex/hooks.json"),
        m.home.join(".cursor/mcp.json"),
        m.repo.join(".vscode/mcp.json"),
        m.desktop().join("claude_desktop_config.json"),
        m.repo.join("AGENTS.md"),
        m.repo.join("CLAUDE.md"),
        hooks.join("post-commit"),
        hooks.join("post-merge"),
        hooks.join("post-checkout"),
        m.repo.join(".git/info/exclude"),
    ];
    let mut listed = changed.clone();
    listed.sort();
    expected.sort();
    assert_eq!(listed, expected, "{first:#}");
    for (path, (bytes, _)) in &before {
        if changed.contains(path) {
            let backup = graphicle_runtime::agent_files::backup_path(path);
            assert_eq!(
                &std::fs::read(&backup).unwrap(),
                bytes,
                "{}",
                backup.display()
            );
        }
    }
    assert!(first["model"]["state"].is_string(), "{first:#}");

    // A second run changes nothing and says so.
    let after_first = m.files();
    let second = m.graphicle(&["setup", "--yes"]);
    assert!(
        states(&second, "clients", "client")
            .iter()
            .all(|(_, state)| state == "already set"),
        "{second:#}"
    );
    assert!(
        second["capture"]["clients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|client| client["state"] == "already set")
    );
    assert!(
        states(&second, "instructions", "file")
            .iter()
            .all(|(_, state)| state == "already set"),
        "{second:#}"
    );
    assert_eq!(second["git_hooks"]["state"], "already set", "{second:#}");
    assert_eq!(second["files_changed"], json!([]), "{second:#}");
    assert_eq!(m.files(), after_first, "the second run wrote nothing");
    // From a subfolder, setup finds the same project.
    let from_src = m.graphicle_in(&m.repo.join("src"), &["setup", "--yes"]);
    assert_eq!(from_src["project"]["folder"], json!(m.repo), "{from_src:#}");
    assert_eq!(from_src["project"]["id"], json!(id));
    assert_eq!(from_src["files_changed"], json!([]), "{from_src:#}");
    assert_eq!(m.files(), after_first);

    // disconnect --all: everything Graphicle added is gone, nothing else
    // changed (bytes and modes), and no backup is left.
    let undone = m.graphicle(&["disconnect", "--all"]);
    assert_eq!(undone["kept_backups"], json!([]), "{undone:#}");
    let after = m.files();
    let differences: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(differences.is_empty(), "{differences:#?}\n{undone:#}");
    assert!(!m.data.join("agent-changes.json").exists());
    // Nothing is left to remove.
    let again = m.graphicle(&["disconnect", "--all"]);
    assert_eq!(again["files"], json!([]), "{again:#}");
}

/// One stdio session of the entry setup wrote in `.mcp.json` (its own
/// command and arguments, started in the repository as Claude Code starts
/// it), answering `requests`: the replies by id.
fn session(m: &Machine, requests: &[Value]) -> impl Fn(u64) -> Value + use<> {
    let entry = read_json(&m.repo.join(".mcp.json"))["mcpServers"]["graphicle"].clone();
    let program = entry["command"].as_str().unwrap().to_string();
    let args: Vec<String> = entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().to_string())
        .collect();
    let input = requests
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut command = Command::new(&program);
    m.environment(&mut command);
    command
        .current_dir(&m.repo)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crate::fork_guard::spawn(&mut command).unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let replies: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    move |id: u64| {
        replies
            .iter()
            .find(|reply| reply["id"] == id)
            .unwrap_or_else(|| panic!("no reply {id}: {replies:#?}"))["result"]
            .clone()
    }
}

/// `initialize`, `tools/list`, then a graph tool and a recall tool on the
/// fixture repository's `cents()`.
fn graph_and_recall() -> Vec<Value> {
    vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"easy-setup-test","version":"0"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"query_graph","arguments":{"question":"settle_invoice cents","structured":true}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"recall_project","arguments":{"question":"How does settle_invoice use cents to round the amount?","structured":true}}}),
    ]
}

/// The `stable_id` `query_graph` (reply 3) cites `cents()` by, checked
/// against the file, and the same identity in `recall_project` (reply 4).
fn cents_cited_once(reply: &dyn Fn(u64) -> Value) -> String {
    let graph = reply(3);
    assert_eq!(graph["isError"], false, "{graph:#}");
    assert!(
        graph["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cents()"),
        "{graph:#}"
    );
    let cents = graph["structuredContent"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["label"] == "cents()")
        .unwrap_or_else(|| panic!("{:#}", graph["structuredContent"]))
        .clone();
    assert_eq!(cents["checked"], true, "{cents:#}");
    assert_eq!(cents["source_id"], "file:src/money.py", "{cents:#}");
    let stable_id = cents["stable_id"].as_str().unwrap().to_string();
    let recall = reply(4);
    assert_eq!(recall["isError"], false, "{recall:#}");
    let from_recall = recall["structuredContent"]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|window| window.get("code_graph"))
        .find(|fact| fact["label"] == "cents()")
        .unwrap_or_else(|| panic!("{:#}", recall["structuredContent"]["evidence"]))
        .clone();
    assert_eq!(
        from_recall["stable_id"],
        json!(stable_id),
        "{from_recall:#}"
    );
    stable_id
}

/// The one MCP server through the easy flow, end to end, with Claude Code
/// alone. `graphicle setup` gives it the five essential tools and one
/// sentence of instructions, no guard hooks and no AGENTS.md section (the
/// server's instructions are Claude Code's); one stdio session of the entry
/// lists exactly those tools and answers a graph tool (`query_graph`, citing
/// the function with checked bytes) and a recall tool (`recall_project`,
/// citing the same `stable_id`). `--tools all --guards` brings back 0.1.0's
/// setup for Claude Code, but for the session-start note (see the
/// CHANGELOG): the whole server, where a memory tool (`propose_memory`)
/// drafts a memory anchored to the function its quote lies in, the guard
/// hooks, which point a search in the repository to the graph tools, and
/// 0.1.0's AGENTS.md section. A later setup without them returns to the
/// defaults, removes the guard hooks and brings the section up to date.
/// `disconnect --all` then leaves every file as it was.
#[test]
fn setup_then_one_mcp_session_answers_graph_and_memory_tools() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    let before = m.files();

    let report = m.graphicle(&["setup", "--yes", "--clients", "claude-code"]);
    assert_eq!(report["project"]["graph"]["status"], "built", "{report:#}");
    let client = &report["clients"][0];
    assert_eq!(client["client"], "claude-code", "{report:#}");
    assert_eq!(client["state"], "added", "{report:#}");
    assert_eq!(client["tools"], "essentials", "{report:#}");
    assert!(client.get("guard").is_none(), "{report:#}");
    let access = client["access"].as_str().unwrap_or_default();
    assert!(
        access.starts_with("five read-only tools") && !access.contains("memory drafts"),
        "{report:#}"
    );
    // Claude Code alone: no AGENTS.md section.
    assert_eq!(report["instructions"][0]["state"], "skipped", "{report:#}");
    assert!(
        report["instructions"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Claude Code is the only agent connected"),
        "{report:#}"
    );
    assert!(!m.repo.join("AGENTS.md").exists());
    let mcp_file = m.repo.join(".mcp.json");
    let settings = m.repo.join(".claude").join("settings.local.json");
    for file in [&mcp_file, &settings] {
        assert!(
            report["files_changed"]
                .as_array()
                .unwrap()
                .contains(&json!(file)),
            "{}: {report:#}",
            file.display()
        );
    }
    let local = read_json(&settings);
    assert!(local["hooks"].get("PreToolUse").is_none(), "{local:#}");
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(
        text.contains("one MCP server, five of its tools: query_graph, get_node, get_neighbors, recall_project, read_project_source"),
        "{text}"
    );
    assert!(!text.contains("Graph guard"), "{text}");

    let entry = read_json(&mcp_file)["mcpServers"]["graphicle"].clone();
    let args: Vec<&str> = entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(
        args.ends_with(&["mcp", "--project", ".", "--tools", "essentials"]),
        "{args:?}"
    );
    let reply = session(&m, &graph_and_recall());
    let initialized = reply(1);
    assert_eq!(
        initialized["instructions"],
        graphicle_runtime::api::ESSENTIAL_INSTRUCTIONS,
        "{initialized:#}"
    );
    assert!(
        initialized["capabilities"].get("resources").is_some(),
        "{initialized:#}"
    );
    let mut listed: Vec<String> = reply(2)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    listed.sort();
    let mut essentials = graphicle_runtime::api::ESSENTIAL_TOOLS.map(String::from);
    essentials.sort();
    assert_eq!(listed, essentials);
    let stable_id = cents_cited_once(&reply);

    // --tools all --guards: 0.1.0's setup for Claude Code.
    let whole = m.graphicle(&[
        "setup",
        "--yes",
        "--clients",
        "claude-code",
        "--tools",
        "all",
        "--guards",
    ]);
    let client = &whole["clients"][0];
    assert_eq!(client["state"], "updated", "{whole:#}");
    assert_eq!(client["tools"], "all", "{whole:#}");
    assert_eq!(client["guard"]["state"], "added", "{whole:#}");
    // --prompt-context: Claude Code's prompt hook, one UserPromptSubmit
    // entry beside the other hooks; a setup without it leaves it as it is.
    let with_prompt = [
        "setup",
        "--yes",
        "--clients",
        "claude-code",
        "--tools",
        "all",
        "--guards",
        "--prompt-context",
    ];
    let prompted = m.graphicle(&with_prompt);
    assert_eq!(prompted["prompt_context"]["state"], "added", "{prompted:#}");
    let hooked = read_json(&m.repo.join(".claude/settings.local.json"));
    let groups = hooked["hooks"]["UserPromptSubmit"].clone();
    assert_eq!(groups.as_array().unwrap().len(), 1, "{hooked:#}");
    assert!(groups[0].get("matcher").is_none(), "{groups:#}");
    let handler = &groups[0]["hooks"][0];
    assert_eq!(handler["type"], "command", "{handler:#}");
    assert_eq!(
        handler["timeout"],
        graphicle_runtime::prompt_hook::HOOK_TIMEOUT
    );
    let command = handler["command"].as_str().unwrap();
    assert!(
        command.ends_with(" hook claude-code prompt-context") && command.contains(" --data-dir "),
        "{command}"
    );
    assert!(hooked["hooks"].get("SessionStart").is_some());
    assert!(hooked["hooks"].get("PreToolUse").is_some());
    let again = m.graphicle(&with_prompt);
    assert_eq!(again["prompt_context"]["state"], "already set", "{again:#}");
    let without = m.graphicle(&with_prompt[..7]);
    assert!(without.get("prompt_context").is_none(), "{without:#}");
    assert_eq!(
        read_json(&m.repo.join(".claude/settings.local.json"))["hooks"]["UserPromptSubmit"],
        groups
    );
    // 0.1.0's AGENTS.md section, with Claude Code alone too.
    let agents = std::fs::read_to_string(m.repo.join("AGENTS.md")).unwrap();
    assert!(
        agents.contains("This repository is indexed by Graphicle")
            && agents.contains("`session_timeline`"),
        "{agents}"
    );
    assert!(
        client["access"].as_str().unwrap().contains("memory drafts"),
        "{whole:#}"
    );
    let args = read_json(&mcp_file)["mcpServers"]["graphicle"]["args"].clone();
    assert_eq!(
        args.as_array().unwrap()[args.as_array().unwrap().len() - 4..],
        [
            json!("mcp"),
            json!("--project"),
            json!("."),
            json!("--allow-learning")
        ],
        "{args:#}"
    );
    // A plain `connect claude-code` (no --tools) keeps that entry as it is.
    let kept = m.graphicle(&["connect", "claude-code"]);
    assert_eq!(kept["unchanged"], true, "{kept:#}");
    assert_eq!(kept["tools"], "all", "{kept:#}");
    assert_eq!(
        read_json(&mcp_file)["mcpServers"]["graphicle"]["args"],
        args
    );
    let mut requests = graph_and_recall();
    requests.push(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"propose_memory","arguments":{"kind":"decision","title":"Amounts are rounded to cents","body":"cents() rounds an amount to whole cents before an invoice is settled.","evidence":[{"source_id":"file:src/money.py","quote":"return round(value * 100) / 100"}],"idempotency_key":"rounding-1"}}}));
    requests.push(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"project_memory","arguments":{}}}));
    let reply = session(&m, &requests);
    // One server: the graph tools under Graphify's names, recall and memory.
    let listed: Vec<String> = reply(2)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    for name in [
        "query_graph",
        "get_node",
        "get_neighbors",
        "shortest_path",
        "recall_project",
        "read_project_source",
        "project_memory",
        "search_project_memory",
        "propose_memory",
        "graph_history_stats",
    ] {
        assert!(listed.contains(&name.to_string()), "{name}: {listed:?}");
    }
    assert_eq!(cents_cited_once(&reply), stable_id);
    // A memory tool: a draft for review, anchored to the function its quote
    // lies in, listed with that symbol.
    let proposed = reply(5);
    assert_eq!(proposed["isError"], false, "{proposed:#}");
    assert_eq!(
        proposed["structuredContent"]["state"], "draft",
        "{proposed:#}"
    );
    let memory_id = proposed["structuredContent"]["memory_id"]
        .as_str()
        .unwrap()
        .to_string();
    let memories = reply(6);
    assert_eq!(memories["isError"], false, "{memories:#}");
    let listed = memories["content"][0]["text"].as_str().unwrap();
    assert!(
        listed.contains(&memory_id) && listed.contains(&stable_id),
        "{memory_id} anchored to {stable_id}: {listed}"
    );

    // The guard hooks: a search in the repository is pointed to the tools.
    let hook = |kind: &str, payload: Value| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        m.environment(&mut command);
        command
            .current_dir(&m.repo)
            .arg("--data-dir")
            .arg(&m.data)
            .args(["hook", "claude-code", kind])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::fork_guard::spawn(&mut command).unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let nudge = hook(
        "guard-search",
        json!({"cwd":m.repo,"tool_name":"Grep","tool_input":{"pattern":"settle_invoice"}}),
    );
    assert!(
        nudge.contains("query_graph") && nudge.contains("recall_project"),
        "{nudge}"
    );
    let guarded = read_json(&settings)["hooks"]["PreToolUse"].to_string();
    assert!(
        guarded.contains(" hook claude-code guard-search"),
        "{guarded}"
    );

    // Setup again without them: the essentials, and the guard hooks go
    // (the capture hooks stay).
    let back = m.graphicle(&["setup", "--yes", "--clients", "claude-code"]);
    let client = &back["clients"][0];
    assert_eq!(client["state"], "updated", "{back:#}");
    assert_eq!(client["tools"], "essentials", "{back:#}");
    assert_eq!(client["guard"]["state"], "removed", "{back:#}");
    let agents = std::fs::read_to_string(m.repo.join("AGENTS.md")).unwrap();
    assert!(
        !agents.contains("This repository is indexed by Graphicle")
            && agents
                .to_lowercase()
                .contains(graphicle_runtime::agent_instructions::ROUTING_GREP),
        "{agents}"
    );
    assert!(
        back["files_changed"]
            .as_array()
            .unwrap()
            .contains(&json!(settings)),
        "{back:#}"
    );
    let local = read_json(&settings);
    assert!(local["hooks"].get("PreToolUse").is_none(), "{local:#}");
    assert!(local["hooks"].get("Stop").is_some(), "{local:#}");
    let text = graphicle_runtime::setup::render_setup(&back);
    assert!(
        text.contains("graphicle setup --guards turns them on"),
        "{text}"
    );
    let again = m.graphicle(&["setup", "--yes", "--clients", "claude-code"]);
    assert_eq!(again["files_changed"], json!([]), "{again:#}");

    // disconnect --all: every file as it was (Git's index aside, which the
    // freshness checks' `git status` may refresh), no backup left.
    let undone = m.graphicle(&["disconnect", "--all"]);
    assert_eq!(undone["kept_backups"], json!([]), "{undone:#}");
    let after = m.files();
    let differences: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| !path.ends_with(".git/index"))
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(differences.is_empty(), "{differences:#?}\n{undone:#}");
}

/// The switch from Graphify replaces its MCP entry and its CLAUDE.md
/// section, keeps `graphify-out/` and the skill, and `disconnect` puts both
/// back exactly. Without a terminal or --yes, AGENTS.md is not created.
#[test]
fn setup_switches_from_graphify_and_disconnect_puts_it_back() {
    let m = Machine::new();
    write(&m.repo.join("graphify-out/graph.json"), "{}");
    write(
        &m.repo.join(".mcp.json"),
        &json!({"mcpServers":{"graphify":{"command":"graphify","args":["--mcp"]},"other":other()}})
            .to_string(),
    );
    // The team's own rules follow Graphify's section under a level-one
    // heading: they are not Graphify's.
    let claude_md = "# App\n\n## graphify\n\nThis project has a graphify knowledge graph at graphify-out/.\n\n```sh\n# rebuild it\ngraphify .\n```\n\n# Team rules\n\nNever push to main.\n";
    write(&m.repo.join("CLAUDE.md"), claude_md);
    // Graphify's PreToolUse hook, as `graphify claude install` writes it.
    write(
        &m.repo.join(".claude/settings.json"),
        r#"{"hooks":{"PreToolUse":[{"matcher":"Glob|Grep","hooks":[{"type":"command","command":"[ -f graphify-out/graph.json ] && echo graphify || true"}]}]}}"#,
    );
    write(
        &m.home.join(".claude/skills/graphify/SKILL.md"),
        "# graphify\n",
    );
    let before = m.files();

    let report = m.graphicle(&[
        "setup",
        "--switch-from-graphify",
        "--clients",
        "claude-code",
        "--no-hooks",
        "--no-capture",
    ]);
    assert_eq!(report["graphify"]["switched"], true, "{report:#}");
    let kept = [
        m.repo.join("graphify-out"),
        m.home.join(".claude/skills/graphify"),
    ];
    if cfg!(windows) {
        // Windows reads `\` and `/` alike, and the product joins
        // `skills/graphify` onto the `.claude` folder: compare as paths.
        let reported = report["graphify"]["kept"].as_array().unwrap();
        assert_eq!(reported.len(), kept.len(), "{report:#}");
        for (reported, kept) in reported.iter().zip(&kept) {
            assert_eq!(
                Path::new(reported.as_str().unwrap()),
                kept.as_path(),
                "{report:#}"
            );
        }
    } else {
        assert_eq!(report["graphify"]["kept"], json!(kept));
    }
    let servers = read_json(&m.repo.join(".mcp.json"))["mcpServers"].clone();
    assert!(servers.get("graphify").is_none(), "{servers:#}");
    assert!(servers.get("graphicle").is_some() && servers.get("other").is_some());
    let section = graphicle_runtime::agent_instructions::section();
    assert_eq!(
        std::fs::read_to_string(m.repo.join("CLAUDE.md")).unwrap(),
        format!("# App\n\n{section}\n\n# Team rules\n\nNever push to main.\n")
    );
    // The lines it replaced are named, and the hook setup does not edit.
    let claude = report["instructions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|written| written["file"] == json!(m.repo.join("CLAUDE.md")))
        .cloned()
        .unwrap();
    assert_eq!(claude["lines"], json!([3, 10]), "{report:#}");
    assert_eq!(
        report["graphify"]["hook"]["file"],
        json!(m.repo.join(".claude/settings.json")),
        "{report:#}"
    );
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(
        text.contains("replaced the graphify section (its lines 3-10 are in the backup)"),
        "{text}"
    );
    assert!(
        text.contains("Graphify's hook in .claude/settings.json"),
        "{text}"
    );
    assert!(m.repo.join("graphify-out/graph.json").is_file());
    assert!(m.home.join(".claude/skills/graphify/SKILL.md").is_file());
    assert!(
        !m.repo.join("AGENTS.md").exists(),
        "created only with consent"
    );
    assert_eq!(report["instructions"][0]["state"], "skipped", "{report:#}");
    assert_eq!(report["git_hooks"]["state"], "skipped");
    assert_eq!(report["capture"]["state"], "skipped");

    let undone = m.graphicle(&["disconnect"]);
    assert_eq!(m.files(), before, "{undone:#}");
    let text = graphicle_runtime::disconnect::render_disconnect(&undone);
    assert!(
        text.contains(".mcp.json: removed the graphicle entry and put back Graphify's graphify entry; the file is back as it was (from its backup)"),
        "{text}"
    );
    assert!(
        text.contains("CLAUDE.md: replaced the Graphicle section with Graphify's; the file is back as it was (from its backup)"),
        "{text}"
    );
}

/// `connect` without a client connects the clients found here (`--all`
/// without asking), a second time changes nothing, and `disconnect
/// <client>` removes that client's entry; with no client installed it says
/// how to name one.
#[test]
fn connect_without_a_client_connects_what_is_installed() {
    let m = Machine::new();
    let refused = m.run(&m.repo, &["connect", "--all"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("No supported agent client was found"),
        "{refused:?}"
    );
    std::fs::create_dir_all(m.home.join(".cursor")).unwrap();
    m.graphicle(&["sync", "."]);
    let reply = m.graphicle(&["connect", "--all"]);
    assert_eq!(reply["detected"][0]["client"], "cursor", "{reply:#}");
    assert_eq!(reply["connected"][0]["entry"], "graphicle-app", "{reply:#}");
    let file = m.home.join(".cursor/mcp.json");
    assert!(read_json(&file)["mcpServers"]["graphicle-app"].is_object());
    let again = m.graphicle(&["connect", "--all"]);
    assert_eq!(again["connected"][0]["unchanged"], true, "{again:#}");
    // A single client's reply keeps its fields.
    let single = m.graphicle(&["connect", "cursor"]);
    assert_eq!(single["entry"], "graphicle-app");
    assert_eq!(single["unchanged"], true);
    let undone = m.graphicle(&["disconnect", "cursor"]);
    assert_eq!(undone["files"][0]["state"], "deleted", "{undone:#}");
    assert!(!file.exists() && m.home.join(".cursor").is_dir());
}

/// Muse Code: `connect muse` adds the project's entry to the `mcp_servers`
/// of `~/.config/muse/settings.json` with its transport, keeps the file's
/// other keys and adds the `schema_version` a file without one lacks; a
/// second connect changes nothing; `disconnect muse` removes only the entry.
#[test]
fn muse_code_gets_an_entry_in_its_settings() {
    let m = Machine::new();
    let settings = m.home.join(".config/muse/settings.json");
    write(
        &settings,
        "{\n  \"tui\": {\"terminal_background\": \"dark\"},\n  \"mcp_servers\": {\"other\": {\"transport\": \"stdio\", \"command\": \"other-server\", \"args\": []}}\n}\n",
    );
    m.graphicle(&["sync", "."]);
    let reply = m.graphicle(&["connect", "muse"]);
    assert_eq!(reply["entry"], "graphicle-app", "{reply:#}");
    let document = read_json(&settings);
    let entry = &document["mcp_servers"]["graphicle-app"];
    assert_eq!(entry["transport"], "stdio", "{document:#}");
    assert_eq!(entry["mode"], "optional");
    // The whole server, as for the other agents with one settings file.
    let args = entry["args"].as_array().unwrap();
    assert!(
        args.iter().any(|a| a == "mcp") && !args.iter().any(|a| a == "--tools"),
        "{entry}"
    );
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["tui"]["terminal_background"], "dark");
    assert_eq!(document["mcp_servers"]["other"]["command"], "other-server");
    let again = m.graphicle(&["connect", "muse"]);
    assert_eq!(again["unchanged"], true, "{again:#}");
    let undone = m.graphicle(&["disconnect", "muse"]);
    let after = read_json(&settings);
    assert!(
        after["mcp_servers"].get("graphicle-app").is_none(),
        "{undone:#}"
    );
    assert_eq!(after["mcp_servers"]["other"]["command"], "other-server");
    assert_eq!(after["tui"]["terminal_background"], "dark");
}

/// OpenCode without its program: setup finds it by its folder
/// (`$XDG_CONFIG_HOME/opencode`), adds the project's entry to the global
/// `opencode.json` in OpenCode 1.x's shape (the version is unknown), which
/// 2.x reads too, keeps the file's other settings and names the graph
/// engine's skill install; a second connect changes nothing; `disconnect
/// opencode` puts the file back byte for byte.
#[test]
fn opencode_gets_a_1x_entry_without_its_program() {
    let m = Machine::new();
    let config = m.home.join(".config/opencode/opencode.json");
    let original =
        "{\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"theme\": \"dark\"\n}\n";
    write(&config, original);
    let report = m.graphicle(&["setup", "--yes", "--no-hooks"]);
    assert_eq!(
        states(&report, "clients", "client"),
        [("opencode".to_string(), "added".to_string())],
        "{report:#}"
    );
    assert!(
        report["clients"][0]["skill"]
            .as_str()
            .is_some_and(|skill| skill.contains("graphicle graph install --platform opencode")),
        "{report:#}"
    );
    let document = read_json(&config);
    let entry = &document["mcp"]["graphicle-app"];
    assert_eq!(entry["type"], "local", "{document:#}");
    assert_eq!(entry["enabled"], true, "{document:#}");
    assert!(entry.get("args").is_none(), "{entry}");
    let command: Vec<&str> = entry["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word.as_str().unwrap())
        .collect();
    assert!(
        Path::new(command[0])
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("graphicle")),
        "{entry}"
    );
    assert!(
        command.contains(&"mcp") && command.contains(&"--project"),
        "{entry}"
    );
    assert!(document["mcp"].get("servers").is_none(), "{document:#}");
    assert_eq!(document["theme"], "dark");
    assert_eq!(document["$schema"], "https://opencode.ai/config.json");
    let again = m.graphicle(&["connect", "opencode"]);
    assert_eq!(again["unchanged"], true, "{again:#}");
    assert_eq!(again["entry"], "graphicle-app");
    let undone = m.graphicle(&["disconnect", "opencode"]);
    assert_eq!(undone["files"][0]["state"], "restored", "{undone:#}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
}

/// A fake `opencode` program in the machine's `bin` that prints `version`
/// for `opencode --version`.
#[cfg(unix)]
fn fake_opencode(m: &Machine, version: &str) {
    use std::os::unix::fs::PermissionsExt;
    let program = m.bin.join("opencode");
    write(&program, &format!("#!/bin/sh\necho '{version}'\n"));
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// OpenCode 2: found by its program on `PATH`, it gets the entry in
/// `mcp.servers` without `enabled`; a second connect changes nothing; an
/// older copy of the entry in 1.x's place goes with it on `disconnect`,
/// which deletes the file `connect` created. A file that already has
/// `mcp.servers` gets 2.x's shape whatever the version says, and is put
/// back as it was.
#[cfg(unix)]
#[test]
fn opencode_2_gets_its_entry_in_mcp_servers() {
    let m = Machine::new();
    fake_opencode(&m, "opencode 2.3.0");
    m.graphicle(&["sync", "."]);
    let reply = m.graphicle(&["connect", "--all"]);
    assert_eq!(reply["detected"][0]["client"], "opencode", "{reply:#}");
    assert_eq!(
        reply["detected"][0]["evidence"],
        json!(m.bin.join("opencode"))
    );
    let config = m.home.join(".config/opencode/opencode.json");
    assert_eq!(reply["connected"][0]["configuration"], json!(config));
    let document = read_json(&config);
    let entry = document["mcp"]["servers"]["graphicle-app"].clone();
    assert_eq!(entry["type"], "local", "{document:#}");
    assert!(
        entry["command"].as_array().is_some_and(|c| c.len() > 3),
        "{entry}"
    );
    assert!(entry.get("enabled").is_none(), "{entry}");
    assert_eq!(
        document["mcp"].as_object().unwrap().len(),
        1,
        "{document:#}"
    );
    let again = m.graphicle(&["connect", "opencode"]);
    assert_eq!(again["unchanged"], true, "{again:#}");
    // An earlier 1.x entry of the same name, beside 2.x's.
    let mut both = document.clone();
    let mut legacy = entry;
    legacy["enabled"] = json!(true);
    both["mcp"]["graphicle-app"] = legacy;
    write(&config, &serde_json::to_string_pretty(&both).unwrap());
    let undone = m.graphicle(&["disconnect", "opencode"]);
    assert_eq!(undone["files"][0]["state"], "deleted", "{undone:#}");
    assert_eq!(
        undone["files"][0]["removed"],
        json!(["removed the graphicle-app entry"])
    );
    assert!(!config.exists() && config.parent().unwrap().is_dir());

    // `mcp.servers` decides, even when the program reports 1.x.
    fake_opencode(&m, "1.18.4");
    let original = "{\n  \"mcp\": {\n    \"servers\": {\n      \"docs\": {\"type\": \"local\", \"command\": [\"node\", \"docs.js\"]}\n    }\n  }\n}\n";
    write(&config, original);
    m.graphicle(&["connect", "opencode"]);
    let document = read_json(&config);
    assert!(
        document["mcp"]["servers"]["graphicle-app"].is_object()
            && document["mcp"].get("graphicle-app").is_none(),
        "{document:#}"
    );
    assert_eq!(
        document["mcp"]["servers"]["docs"]["command"],
        json!(["node", "docs.js"])
    );
    let undone = m.graphicle(&["disconnect", "opencode"]);
    assert_eq!(undone["files"][0]["state"], "restored", "{undone:#}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
}

/// OpenCode's `opencode.jsonc`: its comments and trailing commas are kept,
/// the entry goes where the file's servers are (1.x's `mcp` here), and
/// `disconnect` gives the text back.
#[test]
fn opencode_jsonc_keeps_its_comments() {
    let m = Machine::new();
    let config = m.home.join(".config/opencode/opencode.jsonc");
    let original = "// My OpenCode settings.\n{\n  \"mcp\": {\n    // The docs server.\n    \"docs\": {\"type\": \"local\", \"command\": [\"node\"]}, // npm\n  },\n}\n";
    write(&config, original);
    m.graphicle(&["sync", "."]);
    let reply = m.graphicle(&["connect", "opencode"]);
    assert_eq!(reply["configuration"], json!(config), "{reply:#}");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.starts_with("// My OpenCode settings.\n{\n  \"mcp\": {\n    // The docs server.\n    \"docs\": {\"type\": \"local\", \"command\": [\"node\"]}, // npm\n    \"graphicle-app\": {\n"),
        "{text}"
    );
    let document = graphicle_runtime::json_edit::parse(&text).unwrap();
    assert_eq!(document["mcp"]["graphicle-app"]["enabled"], true, "{text}");
    assert!(!m.home.join(".config/opencode/opencode.json").exists());
    let again = m.graphicle(&["connect", "opencode"]);
    assert_eq!(again["unchanged"], true, "{again:#}");
    let undone = m.graphicle(&["disconnect", "opencode"]);
    assert_eq!(undone["files"][0]["state"], "restored", "{undone:#}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
}

/// A fake `muse` program in the machine's `bin`: it records each call's
/// arguments, one line per call, in `bin/muse.calls`, and answers
/// `plugins … --json` with `{"ok":true}`.
#[cfg(unix)]
fn fake_muse(m: &Machine) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let program = m.bin.join("muse");
    write(
        &program,
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\necho '{{\"ok\":true}}'\n",
            m.bin.join("muse.calls").display()
        ),
    );
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    m.bin.join("muse.calls")
}

/// Muse Code with hooks: `connect muse --hooks` writes Graphicle's plugin
/// into the data folder (the optional server with the flags connect chose,
/// the skill and six hooks, with this program's path and data folder),
/// backs up and installs it with `muse plugins install`, and removes the
/// settings entry an earlier `connect muse` wrote; a later `connect muse`
/// (or setup) adds no entry beside it; the session start adds the kept map
/// before the memory; `disconnect muse` runs `muse plugins remove
/// graphicle` and deletes the package. Without the `muse` program the
/// settings entry is written as before, with the reason.
#[cfg(unix)]
#[test]
fn muse_code_gets_the_plugin_with_hooks() {
    let m = Machine::new();
    let settings = m.home.join(".config/muse/settings.json");
    write(&settings, "{\"schema_version\": 1, \"mcp_servers\": {}}\n");
    m.graphicle(&["sync", "."]);
    // No muse program: the entry, and why there is no plugin.
    let fallback = m.graphicle(&["connect", "muse", "--hooks"]);
    assert_eq!(fallback["plugin"]["state"], "skipped", "{fallback:#}");
    assert!(read_json(&settings)["mcp_servers"]["graphicle-app"].is_object());
    let calls = fake_muse(&m);
    let reply = m.graphicle(&["connect", "muse", "--hooks", "--allow-learning"]);
    assert_eq!(reply["plugin"], "installed", "{reply:#}");
    let project = reply["project"]["id"].as_str().unwrap().to_string();
    let package = m.data.join("muse-code-plugin");
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().trim(),
        format!(
            "plugins install --scope user --json -- {}",
            package.display()
        )
    );
    let manifest = read_json(&package.join(".muse-plugin/plugin.json"));
    assert_eq!(manifest["name"], "graphicle");
    let server = manifest["capabilities"]["mcpServers"][0]["command"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(server[1], "--data-dir");
    assert_eq!(server[2], m.data.to_string_lossy().as_ref());
    assert!(server.ends_with(&[json!("--or-workspace"), json!("--allow-learning")]));
    assert_eq!(
        manifest["capabilities"]["mcpServers"][0]["mode"],
        "optional"
    );
    assert_eq!(
        manifest["capabilities"]["hooks"].as_array().unwrap().len(),
        6
    );
    assert!(package.join("skills/graphicle/SKILL.md").is_file());
    // The plugin's server replaces the settings entry, backed up first.
    let after = read_json(&settings);
    assert!(
        after["mcp_servers"].get("graphicle-app").is_none(),
        "{after:#}"
    );
    assert!(
        m.home
            .join(".config/muse/settings.json.graphicle-bak")
            .is_file()
    );
    // With the plugin installed, connect without --hooks keeps it and adds
    // no settings entry beside it.
    let again = m.graphicle(&["connect", "muse"]);
    assert_eq!(again["plugin"], "current", "{again:#}");
    assert_eq!(again["unchanged"], true);
    assert!(
        read_json(&settings)["mcp_servers"]
            .get("graphicle-app")
            .is_none()
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);

    // The session start: the kept map first, then the memory section.
    let tokens = graphicle_runtime::muse_code::SESSION_PACK_TOKENS.to_string();
    let built = m.run(
        &m.repo,
        &[
            "hook",
            "muse",
            "pack",
            "--project",
            &project,
            "--pack-tokens",
            &tokens,
        ],
    );
    assert!(built.status.success());
    // Built here, or by the build connect started (which holds the lock).
    let map = graphicle_runtime::muse_code::pack_path(
        &m.data,
        &project,
        graphicle_runtime::muse_code::SESSION_PACK_TOKENS,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !map.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let map_text = std::fs::read_to_string(&map).unwrap();
    assert!(map_text.contains("src/billing.py"), "{map_text}");
    let mut start = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    m.environment(&mut start);
    start
        .current_dir(&m.repo)
        .arg("--data-dir")
        .arg(&m.data)
        .args(["hook", "muse", "session-start"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = start.spawn().unwrap();
    {
        use std::io::Write;
        let payload = json!({"hook_event_name":"SessionStart","session_id":"s-1","source":"startup","cwd":m.repo});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
    }
    let started = child.wait_with_output().unwrap();
    let output: Value = serde_json::from_slice(&started.stdout).unwrap();
    let context = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    assert!(context.starts_with(map_text.trim_end()), "{context}");
    assert!(
        context.contains("Graphicle: use its MCP tools"),
        "{context}"
    );

    let undone = m.graphicle(&["disconnect", "muse"]);
    assert!(!package.exists(), "{undone:#}");
    assert!(
        std::fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .any(|line| line == "plugins remove graphicle --json"),
        "{undone:#}"
    );
}

/// Setup leaves Graphicle's Muse Code plugin to `connect muse --hooks`
/// (a preview): with the `muse` program found it writes the settings entry
/// as before, installs nothing, and says how to add the plugin.
#[cfg(unix)]
#[test]
fn setup_keeps_the_muse_code_plugin_opt_in() {
    let m = Machine::new();
    let settings = m.home.join(".config/muse/settings.json");
    write(&settings, "{\"schema_version\": 1, \"mcp_servers\": {}}\n");
    let calls = fake_muse(&m);
    let report = m.graphicle(&[
        "setup",
        "--yes",
        "--clients",
        "muse",
        "--no-instructions",
        "--no-hooks",
        "--json",
    ]);
    let muse = &report["clients"][0];
    assert_eq!(muse["client"], "muse", "{report:#}");
    assert_eq!(muse["plugin"]["state"], "off", "{report:#}");
    assert!(read_json(&settings)["mcp_servers"]["graphicle-app"].is_object());
    assert!(!calls.exists(), "setup ran muse");
    assert!(!m.data.join("muse-code-plugin").exists());
}

/// Muse Code's session logs become sources: `sessions import --client
/// muse` reads Muse Code's session root (`$XDG_DATA_HOME/muse/sessions`),
/// skips sub-agents' logs, and imports each finished turn into the project
/// of the log's workspace.
#[test]
fn muse_code_sessions_are_captured() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    let record = |sequence: u64, payload_type: &str, payload: Value| {
        json!({"stream":{"kind":"session","id":"9f1c-2"},"sequence":sequence,
            "recorded_at":1_793_000_000_000_000_u64 + sequence,"record_type":"event",
            "payload_type":payload_type,"payload":payload})
        .to_string()
    };
    let run = |event: Value| json!({"kind":"run","run_id":"r1","event":event});
    let log = [
        record(
            1,
            "runtime.session.metadata",
            json!({"workspace_root":m.repo}),
        ),
        record(
            2,
            "agent.run",
            run(json!({"kind":"started","prompt":"Decision: invoices settle monthly, never weekly."})),
        ),
        record(
            3,
            "agent.run",
            run(json!({"kind":"assistant_message_committed","text":"Noted: monthly settlement (src/billing.py:4)."})),
        ),
        record(
            4,
            "agent.run",
            run(json!({"kind":"terminal","terminal":"completed"})),
        ),
    ]
    .join("\n");
    let day = m.home.join(".local/share/muse/sessions/2026/10/27/9f1c-2");
    write(&day.join("session.jsonl"), &format!("{log}\n"));
    write(&day.join("subagent/a1/session.jsonl"), &format!("{log}\n"));
    let reply = m.graphicle(&["sessions", "import", "--client", "muse"]);
    assert_eq!(reply["transcripts"], 1, "{reply:#}");
    assert_eq!(reply["turns_imported"], 1, "{reply:#}");
    let again = m.graphicle(&["sessions", "import", "--client", "muse"]);
    assert_eq!(again["turns_imported"], 0, "{again:#}");
}

/// The plugin's server starts in any folder: `mcp --project .
/// --or-workspace` outside every synced project serves the workspace,
/// where `--project .` alone fails.
#[test]
fn mcp_or_workspace_starts_outside_projects() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    let outside = m.root.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let serve = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        m.environment(&mut command);
        command
            .current_dir(&outside)
            .arg("--data-dir")
            .arg(&m.data)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        {
            use std::io::Write;
            let mut input = child.stdin.take().unwrap();
            input
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
                )
                .unwrap();
        }
        child.wait_with_output().unwrap()
    };
    let strict = serve(&["mcp", "--project", "."]);
    assert!(!strict.status.success());
    let served = serve(&[
        "mcp",
        "--project",
        ".",
        "--or-workspace",
        "--allow-learning",
    ]);
    assert!(
        served.status.success(),
        "{}",
        String::from_utf8_lossy(&served.stderr)
    );
    let reply: Value = serde_json::from_str(
        String::from_utf8_lossy(&served.stdout)
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert!(reply["result"]["serverInfo"].is_object(), "{reply}");
    assert!(String::from_utf8_lossy(&served.stderr).contains("serving the workspace"));
}

/// The Graphicle side of the two-session memory demo (memory_demo.py), with
/// the agent's calls made by hand: the plugin's server takes a decision as a
/// draft memory with a quote from the code; it is not in a session's start
/// until a person approves it (`learning.review`, as the app does); then
/// Muse Code's session start names it by title and id.
#[test]
fn muse_code_session_starts_with_an_approved_memory() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    let proposal = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"propose_memory",
        "arguments":{"kind":"decision","title":"Invoices settle with their tax",
            "body":"settle_invoice adds the tax before rounding to cents; keep it that way.",
            "evidence":[{"source_id":"file:src/billing.py","quote":"    return cents(total + tax)"}],
            "idempotency_key":"demo-1"}}});
    let input = format!(
        "{}\n{proposal}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
    );
    let served = m.run_with_input(
        &m.repo,
        &[
            "mcp",
            "--project",
            ".",
            "--or-workspace",
            "--allow-learning",
        ],
        &input,
    );
    let replies: Vec<Value> = String::from_utf8_lossy(&served.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let saved = &replies[1]["result"];
    assert_eq!(saved["isError"], false, "{saved}");
    let memory = saved["structuredContent"]["memory_id"]
        .as_str()
        .unwrap()
        .to_string();
    let start = |m: &Machine| -> String {
        let payload = json!({"hook_event_name":"SessionStart","session_id":"s-2","source":"startup","cwd":m.repo});
        let output = m.run_with_input(
            &m.repo,
            &["hook", "muse", "session-start", "--pack-tokens", "0"],
            &payload.to_string(),
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(!start(&m).contains(&memory), "a draft is never served");
    let arguments = m.root.join("review.json");
    write(
        &arguments,
        &json!({"memory_id":memory,"expected_revision":1,"decision":"approve","maintainer":"demo",
            "reason":"Checked the quoted line."})
        .to_string(),
    );
    m.graphicle(&[
        "call",
        "learning.review",
        "--arguments",
        arguments.to_str().unwrap(),
    ]);
    let context = start(&m);
    assert!(
        context.contains(&format!(
            "- Invoices settle with their tax (memory {memory})"
        )),
        "{context}"
    );
}

/// Setup outside a Git repository and without a terminal: the project is
/// synced, no client is connected without --yes or --clients, no Git hook
/// is written, AGENTS.md is not created, and nothing outside the data
/// folder changes.
#[test]
fn setup_outside_git_and_without_a_terminal_asks_for_nothing() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    let notes = m.root.join("notes");
    write(&notes.join("plan.md"), "# Plan\n\nShip the easy setup.\n");
    let report = m.graphicle_in(&notes, &["setup"]);
    assert!(report["project"]["files"].as_u64().unwrap() >= 1);
    assert!(
        report["project"]["note"]
            .as_str()
            .unwrap()
            .starts_with("Not a Git repository"),
        "{report:#}"
    );
    assert_eq!(report["clients"], json!([]));
    assert!(
        report["clients_note"]
            .as_str()
            .unwrap()
            .contains("graphicle setup --yes"),
        "{report:#}"
    );
    assert_eq!(report["git_hooks"]["state"], "skipped");
    assert_eq!(report["files_changed"], json!([]), "{report:#}");
    assert!(!notes.join("AGENTS.md").exists());
}

/// The freshness hooks: Git runs them without waiting for the sync; a
/// `core.hooksPath` inside the working tree is left alone, with the line to
/// add there; and, once this build's sync takes `--quiet` (the freshness
/// lane), a commit refreshes the project in the background.
#[test]
fn git_hooks_run_in_the_background_and_respect_core_hooks_path() {
    let m = Machine::new();
    m.graphicle(&["setup", "--yes", "--clients", "none", "--no-instructions"]);
    let status = |m: &Machine| m.graphicle(&["status"])["files"].as_u64().unwrap();
    let files = status(&m);
    write(&m.repo.join("src/extra.py"), "def extra():\n    return 1\n");
    m.git(&m.repo, &["add", "src/extra.py"]);
    let started = std::time::Instant::now();
    m.git(&m.repo, &["commit", "-q", "-m", "extra"]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the hook kept Git waiting"
    );
    let help = m.run(&m.repo, &["sync", "--help"]);
    if String::from_utf8_lossy(&help.stdout).contains("--quiet") {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while status(&m) == files {
            assert!(
                std::time::Instant::now() < deadline,
                "the post-commit hook did not refresh the project"
            );
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    } else {
        eprintln!(
            "sync --quiet is not in this build: the background refresh is checked once it is"
        );
    }

    let husky = m.root.join("work").join("husky");
    write(&husky.join("index.js"), "module.exports = 1;\n");
    m.git(&husky, &["init", "-q"]);
    m.git(&husky, &["config", "core.hooksPath", ".githooks"]);
    write(&husky.join(".githooks/pre-commit"), "#!/bin/sh\nnpm test\n");
    let report = m.graphicle_in(&husky, &["setup", "--yes", "--clients", "none"]);
    let git = &report["git_hooks"];
    assert_eq!(git["state"], "skipped", "{report:#}");
    assert!(git["reason"].as_str().unwrap().contains("core.hooksPath"));
    assert!(
        git["by_hand"]
            .as_str()
            .unwrap()
            .contains(&format!("sync '{}' --quiet", husky.display())),
        "{report:#}"
    );
    assert!(!husky.join(".githooks/post-commit").exists());
}

/// A folder made read-only (0555) while the guard lives, as Claude Code's
/// sandbox leaves `.git/hooks` and `.mcp.json`; `None` when it stays
/// writable (a test run as root), so there is nothing to check.
#[cfg(unix)]
struct ReadOnly(PathBuf);

#[cfg(unix)]
impl ReadOnly {
    fn new(folder: &Path) -> Option<Self> {
        set_mode(folder, 0o555);
        let guard = Self(folder.to_path_buf());
        let probe = folder.join(".probe");
        if std::fs::write(&probe, "").is_ok() {
            let _ = std::fs::remove_file(&probe);
            eprintln!("{} stays writable: nothing to check", folder.display());
            return None;
        }
        Some(guard)
    }
}

#[cfg(unix)]
impl Drop for ReadOnly {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// The three hooks' entries: each skipped, with its file and a reason that
/// names the OS error; the step's line to add by hand, which the summary
/// prints after one line per hook.
#[cfg(unix)]
fn assert_hooks_skipped(m: &Machine, report: &Value) {
    let git = &report["git_hooks"];
    assert_eq!(git["state"], "skipped", "{report:#}");
    let hooks = m.repo.join(".git/hooks");
    let text = graphicle_runtime::setup::render_setup(report);
    let names = ["post-commit", "post-merge", "post-checkout"];
    let entries = git["hooks"].as_array().unwrap();
    assert_eq!(entries.len(), names.len(), "{report:#}");
    for (hook, name) in entries.iter().zip(names) {
        assert_eq!(hook["hook"], name, "{report:#}");
        assert_eq!(hook["file"], json!(hooks.join(name)), "{report:#}");
        assert_eq!(hook["state"], "skipped", "{report:#}");
        let reason = hook["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("not writable: ") && reason.contains("(os error "),
            "{reason}"
        );
        assert!(
            text.contains(&format!(".git/hooks/{name}: {reason}\n")),
            "{text}"
        );
        assert!(!hooks.join(name).exists());
    }
    let by_hand = git["by_hand"].as_str().unwrap();
    assert!(
        by_hand.starts_with(
            "Add this line to post-commit, post-merge and post-checkout in that folder: "
        ) && by_hand.contains(&format!("sync '{}' --quiet", m.repo.display())),
        "{by_hand}"
    );
    assert!(
        text.contains(&format!("                {by_hand}\n")),
        "{text}"
    );
    assert!(text.contains("\nTry:\n"), "the whole summary: {text}");
}

/// Git hooks setup cannot write (Claude Code's sandbox; here a read-only
/// `.git/hooks`) do not stop it: each hook is named with its reason, the
/// summary gives the line to add by hand, and setup finishes.
#[cfg(unix)]
#[test]
fn setup_finishes_when_it_cannot_write_the_git_hooks() {
    let m = Machine::new();
    let Some(_hooks) = ReadOnly::new(&m.repo.join(".git/hooks")) else {
        return;
    };
    let report = m.graphicle(&["setup", "--yes", "--clients", "none"]);
    assert_hooks_skipped(&m, &report);
    // The steps after the hooks ran.
    assert!(report["model"].is_object(), "{report:#}");
    assert_eq!(
        report["files_changed"],
        json!([m.repo.join("AGENTS.md")]),
        "{report:#}"
    );
}

/// With `.mcp.json` not writable too (here in a read-only project folder),
/// the summary has Claude Code's entry to paste into `.mcp.json`, AGENTS.md
/// skipped with its reason and the hooks' line; setup then fails, naming
/// Claude Code, and has changed no file.
#[cfg(unix)]
#[test]
fn setup_prints_each_line_to_add_by_hand_when_mcp_json_is_read_only_too() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    let mcp = m.repo.join(".mcp.json");
    let servers = json!({"mcpServers":{"other":other()}}).to_string();
    write(&mcp, &servers);
    set_mode(&mcp, 0o444);
    let Some(_hooks) = ReadOnly::new(&m.repo.join(".git/hooks")) else {
        return;
    };
    let Some(_folder) = ReadOnly::new(&m.repo) else {
        return;
    };
    let output = m.run(&m.repo, &["setup", "--yes"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("graphicle: Not connected: Claude Code: "),
        "{stderr}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        states(&report, "clients", "client"),
        [("claude-code".to_string(), "failed".to_string())],
        "{report:#}"
    );
    let error = report["clients"][0]["error"].as_str().unwrap();
    assert!(
        error.contains(&format!(
            "add this to the \"mcpServers\" object of {} yourself (docs/mcp.md#other-clients): \"graphicle\": {{",
            mcp.display()
        )),
        "the entry to paste: {error}"
    );
    let agents = &report["instructions"][0];
    assert_eq!(
        agents["file"],
        json!(m.repo.join("AGENTS.md")),
        "{report:#}"
    );
    assert_eq!(agents["state"], "skipped", "{report:#}");
    let reason = agents["reason"].as_str().unwrap();
    assert!(reason.starts_with("not writable: "), "{reason}");
    assert_hooks_skipped(&m, &report);
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(text.contains(&format!("failed: {error}\n")), "{text}");
    assert!(
        text.contains(&format!("AGENTS.md skipped: {reason}\n")),
        "{text}"
    );
    assert!(
        text.contains("\nNothing changed outside the data folder.\n"),
        "not everything was already set: {text}"
    );
    assert_eq!(report["files_changed"], json!([]), "{report:#}");
    assert_eq!(std::fs::read_to_string(&mcp).unwrap(), servers);
    assert!(!m.repo.join("AGENTS.md").exists());
    assert!(!m.repo.join(".mcp.json.graphicle-bak").exists());
}

/// A reason setup gives for a file the file system refused: it names the
/// OS error.
#[cfg(unix)]
fn assert_not_writable(reason: &str) {
    assert!(
        reason.starts_with("not writable: ") && reason.contains("(os error "),
        "{reason}"
    );
}

/// Claude Code's hooks file that setup cannot write (its sandbox; here a
/// read-only `.claude` folder) does not fail the connection: `.mcp.json`
/// stays written and listed, the hooks are skipped with the file and the
/// reason, the summary gives the `connect` command that adds them later,
/// and setup exits 0. That command fails while the file stays read-only,
/// naming it, and adds the hooks once it is writable.
#[cfg(unix)]
#[test]
fn setup_keeps_claude_code_connected_when_its_hooks_file_is_read_only() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    let claude = m.repo.join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let settings = claude.join("settings.local.json");
    let Some(read_only) = ReadOnly::new(&claude) else {
        return;
    };
    let output = m.run(&m.repo, &["setup", "--yes"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Local I/O failed"), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        states(&report, "clients", "client"),
        [("claude-code".to_string(), "added".to_string())],
        "{report:#}"
    );
    let capture = &report["clients"][0]["capture"];
    assert_eq!(capture["state"], "skipped", "{report:#}");
    assert_eq!(capture["file"], json!(settings), "{report:#}");
    assert_eq!(report["capture"]["state"], "skipped", "{report:#}");
    let reason = capture["reason"].as_str().unwrap();
    assert_not_writable(reason);
    let by_hand = capture["by_hand"].as_str().unwrap();
    assert!(
        by_hand.ends_with(&format!(
            ": graphicle --data-dir '{}' connect claude-code --hooks",
            m.data.display()
        )),
        "{by_hand}"
    );
    let mcp = m.repo.join(".mcp.json");
    assert!(read_json(&mcp)["mcpServers"]["graphicle"].is_object());
    let files = report["files_changed"].as_array().unwrap();
    assert!(files.contains(&json!(mcp)), "{report:#}");
    assert!(!files.contains(&json!(settings)), "{report:#}");
    assert!(!settings.exists());
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(
        text.contains(&format!(
            "  {:<13} {:<15} skipped: .claude/settings.local.json: {reason}\n                {by_hand}\n",
            "Capture", "Claude Code"
        )),
        "{text}"
    );
    assert!(text.contains("\n  .mcp.json\n"), "{text}");
    assert!(!text.contains("Finished turns become"), "{text}");
    // `connect --hooks` by hand still fails on the file, and names it.
    let refused = m.run(&m.repo, &["connect", "claude-code", "--hooks"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains(&format!("{}: not writable: ", settings.display()))
            && error.contains("(os error ")
            && !error.contains("Local I/O failed"),
        "{error}"
    );
    // Writable again, the summary's command adds the hooks beside the entry
    // setup wrote, which stays as it is.
    drop(read_only);
    let entry = std::fs::read(&mcp).unwrap();
    let connected = m.graphicle(&["connect", "claude-code", "--hooks", "--json"]);
    assert_eq!(connected["unchanged"], true, "{connected:#}");
    assert!(
        connected["hooks"]["installed"]
            .as_array()
            .is_some_and(|installed| !installed.is_empty()),
        "{connected:#}"
    );
    assert!(read_json(&settings)["hooks"]["Stop"].is_array());
    assert_eq!(std::fs::read(&mcp).unwrap(), entry);
}

/// Codex's hooks file goes the same way: with `~/.codex` read-only once its
/// entry is there, setup keeps Codex connected, skips the hooks with the
/// file and the reason, gives `connect codex --hooks`, and exits 0.
#[cfg(unix)]
#[test]
fn setup_keeps_codex_connected_when_its_hooks_file_is_read_only() {
    let m = Machine::new();
    let codex = m.home.join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    m.graphicle(&["setup", "--yes", "--clients", "codex"]);
    // Its hooks taken out by hand, then its folder read-only.
    let hooks = codex.join("hooks.json");
    write(&hooks, "{\"hooks\":{}}\n");
    let Some(_codex) = ReadOnly::new(&codex) else {
        return;
    };
    let output = m.run(&m.repo, &["setup", "--yes", "--clients", "codex"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Local I/O failed"), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        states(&report, "clients", "client"),
        [("codex".to_string(), "already set".to_string())],
        "{report:#}"
    );
    let capture = &report["clients"][0]["capture"];
    assert_eq!(capture["state"], "skipped", "{report:#}");
    assert_eq!(capture["file"], json!(hooks), "{report:#}");
    let reason = capture["reason"].as_str().unwrap();
    assert_not_writable(reason);
    let by_hand = capture["by_hand"].as_str().unwrap();
    assert!(
        by_hand.ends_with(&format!(
            ": graphicle --data-dir '{}' connect codex --hooks",
            m.data.display()
        )),
        "{by_hand}"
    );
    assert_eq!(std::fs::read_to_string(&hooks).unwrap(), "{\"hooks\":{}}\n");
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(
        text.contains(&format!("skipped: {}: {reason}\n", hooks.display())),
        "{text}"
    );
    assert!(
        text.contains("\nNothing changed outside the data folder.\n"),
        "not everything was already set: {text}"
    );
}

/// Codex's default sandbox keeps the whole `.git` folder read-only, not
/// only its hooks. Setup still connects the agent and prints its summary:
/// the Git hooks are skipped as above, and so is the exclude file, whose
/// lines the summary gives to add by hand; every other file is written.
#[cfg(unix)]
#[test]
fn setup_finishes_when_the_whole_git_folder_is_read_only() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    // The project's own MCP file: its backup needs a line in the exclude
    // file, and so does the settings file setup creates.
    let mcp = m.repo.join(".mcp.json");
    write(&mcp, &json!({"mcpServers":{"other":other()}}).to_string());
    let git = m.repo.join(".git");
    let exclude = git.join("info/exclude");
    let before = std::fs::read(&exclude).unwrap();
    let Some(_hooks) = ReadOnly::new(&git.join("hooks")) else {
        return;
    };
    let Some(_info) = ReadOnly::new(&git.join("info")) else {
        return;
    };
    let Some(_git) = ReadOnly::new(&git) else {
        return;
    };
    let output = m.run(&m.repo, &["setup", "--yes"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Local I/O failed"), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        states(&report, "clients", "client"),
        [("claude-code".to_string(), "added".to_string())],
        "{report:#}"
    );
    assert_eq!(report["capture"]["state"], "on", "{report:#}");
    assert_hooks_skipped(&m, &report);
    let skipped = &report["git_exclude"][0];
    assert_eq!(skipped["file"], json!(exclude), "{report:#}");
    let reason = skipped["reason"].as_str().unwrap();
    assert_not_writable(reason);
    assert_eq!(
        skipped["lines"],
        json!(["*.graphicle-bak", "/.claude/settings.local.json"]),
        "{report:#}"
    );
    assert_eq!(std::fs::read(&exclude).unwrap(), before);
    let settings = m.repo.join(".claude/settings.local.json");
    assert_eq!(
        report["files_changed"],
        json!([mcp, settings]),
        "{report:#}"
    );
    assert!(read_json(&mcp)["mcpServers"]["graphicle"].is_object());
    assert!(m.repo.join(".mcp.json.graphicle-bak").exists());
    let text = graphicle_runtime::setup::render_setup(&report);
    assert!(
        text.contains(&format!(
            "  Git exclude   skipped: .git/info/exclude: {reason}\n                To keep setup's files out of Git, add *.graphicle-bak and /.claude/settings.local.json to it, one per line\n"
        )),
        "{text}"
    );
}

/// A data folder the file system refuses (a sandbox that keeps the home
/// folder read-only) stops setup before it starts, naming the folder.
#[cfg(unix)]
#[test]
fn setup_names_a_data_folder_it_cannot_create() {
    let m = Machine::new();
    let Some(_root) = ReadOnly::new(&m.root) else {
        return;
    };
    let output = m.run(&m.repo, &["setup", "--yes"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("{}: not writable: ", m.data.display()))
            && stderr.contains("(os error ")
            && !stderr.contains("Local I/O failed"),
        "{stderr}"
    );
}

/// `uninstall --purge` disconnects everywhere, says how to remove the
/// program and deletes the data folder; without a terminal it needs --yes.
#[test]
fn uninstall_disconnects_and_purges_only_when_confirmed() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".cursor")).unwrap();
    m.graphicle(&["setup", "--yes", "--no-hooks"]);
    assert!(m.home.join(".cursor/mcp.json").is_file());
    let refused = m.run(&m.repo, &["uninstall", "--purge"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--yes"));
    assert!(
        graphicle_runtime::db::Database::exists(&m.data),
        "nothing purged"
    );
    let report = m.graphicle(&["uninstall", "--purge", "--yes"]);
    assert_eq!(report["purged"], true, "{report:#}");
    assert!(!m.data.exists());
    assert!(!m.home.join(".cursor/mcp.json").exists());
    assert!(!m.repo.join("AGENTS.md").exists());
    // The test program is a build, or runs in a container (as `update`
    // finds it).
    let remove = report["remove_program"]["command"].as_str().unwrap();
    let rm = if cfg!(windows) {
        "Remove-Item -LiteralPath "
    } else {
        "rm "
    };
    assert!(
        remove.starts_with(rm) || remove == "docker compose down --rmi all",
        "{report:#}"
    );
}

/// A PostgreSQL store's schema is on a server others may use: `--purge`
/// leaves it and says so, `--drop-schema` drops it, and never for a folder
/// that is then refused.
#[test]
fn a_purge_leaves_the_postgresql_schema_unless_asked() {
    use graphicle_runtime::store::Store;
    let Ok(url) = std::env::var(graphicle_runtime::db::URL_ENV) else {
        eprintln!("skipped: a PostgreSQL store; GRAPHICLE_DATABASE_URL is not set");
        return;
    };
    let keep = TempDir::new().unwrap();
    let watch = Store::open(keep.path()).unwrap();
    let there = |schema: &str| {
        let count: i64 = watch
            .connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM pg_namespace WHERE nspname=?",
                [schema],
                |r| r.get(0),
            )
            .unwrap();
        count > 0
    };
    let uninstall = |m: &Machine, home: &Path, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        m.environment(&mut command);
        command
            .env("HOME", home)
            .env(graphicle_runtime::db::URL_ENV, &url)
            .current_dir(&m.repo)
            .arg("--data-dir")
            .arg(&m.data)
            .args(args);
        output(command)
    };
    let machine = || {
        let m = Machine::new();
        let schema = Store::open(&m.data).unwrap().schema().to_string();
        assert!(there(&schema));
        (m, schema)
    };

    let (m, schema) = machine();
    let done = uninstall(&m, &m.home, &["uninstall", "--purge", "--yes"]);
    assert!(done.status.success(), "{done:?}");
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(report["purged"], true, "{report:#}");
    assert!(!m.data.exists());
    assert!(there(&schema), "the schema was dropped unasked");
    let left = &report["postgres_schema"];
    assert_eq!(left["state"], "left", "{report:#}");
    assert_eq!(left["schema"], schema.as_str());
    assert!(!left["server"].as_str().unwrap().is_empty());
    let remove = left["remove"].as_str().unwrap();
    assert_eq!(remove, format!("DROP SCHEMA \"{schema}\" CASCADE"));
    watch.connect().unwrap().execute_batch(remove).unwrap();

    // The home folder is never deleted, so its schema stays as well.
    let (m, schema) = machine();
    let refused = uninstall(
        &m,
        &m.data,
        &["uninstall", "--purge", "--drop-schema", "--yes"],
    );
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("delete it yourself"),
        "{refused:?}"
    );
    assert!(m.data.exists());
    assert!(there(&schema), "dropped for a folder that was refused");

    let done = uninstall(
        &m,
        &m.home,
        &["uninstall", "--purge", "--drop-schema", "--yes"],
    );
    assert!(done.status.success(), "{done:?}");
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(report["postgres_schema"]["state"], "dropped", "{report:#}");
    assert!(!m.data.exists());
    assert!(!there(&schema));
    watch.pool.drop_schema().unwrap();
}

/// `--drop-schema` is refused for a store that is not in PostgreSQL, and
/// nothing is undone.
#[test]
fn drop_schema_is_refused_for_a_sqlite_store() {
    let m = Machine::new();
    m.graphicle(&["setup", "--yes", "--no-hooks"]);
    let alone = m.run(&m.repo, &["uninstall", "--drop-schema", "--yes"]);
    assert!(!alone.status.success());
    let refused = m.run(&m.repo, &["uninstall", "--purge", "--drop-schema", "--yes"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(error.contains("--drop-schema"), "{error}");
    assert!(m.data.exists());
}

/// A package of a monorepo may link its `.claude` to the top one: setup and
/// disconnect follow it, as the engine's installer does.
#[cfg(unix)]
#[test]
fn a_package_may_link_its_client_folder_to_the_repositorys() {
    let m = Machine::new();
    m.graphicle(&["setup", "--yes", "--no-hooks"]);
    let package = m.repo.join("packages/a");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::create_dir_all(m.repo.join(".claude")).unwrap();
    write(&package.join("one.py"), "def one():\n    return 1\n");
    std::os::unix::fs::symlink("../../.claude", package.join(".claude")).unwrap();
    m.graphicle_in(&package, &["connect", "claude-code", "--hooks"]);
    let settings = m.repo.join(".claude/settings.local.json");
    assert!(read_json(&settings)["hooks"]["Stop"].is_array());
    assert!(package.join(".claude").is_symlink());
    m.graphicle_in(&package, &["disconnect"]);
    let left = std::fs::read_to_string(&settings).unwrap_or_default();
    assert!(!left.contains("graphicle"), "{left}");
}

/// A client whose file cannot be read is reported with the entry to paste,
/// the others are connected, and setup exits with an error that names it;
/// VS Code's JSONC (comments, trailing commas) is read and edited in place.
#[test]
fn setup_reports_a_client_it_could_not_connect() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".vscode")).unwrap();
    std::fs::create_dir_all(m.home.join(".cursor")).unwrap();
    let broken = "{\"servers\": {\n";
    write(&m.repo.join(".vscode/mcp.json"), broken);
    let output = m.run(&m.repo, &["setup", "--yes", "--no-hooks"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("graphicle: Not connected: VS Code: "),
        "{stderr}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        states(&report, "clients", "client"),
        [
            ("cursor".to_string(), "added".to_string()),
            ("vscode".to_string(), "failed".to_string())
        ],
        "{report:#}"
    );
    let error = report["clients"][1]["error"].as_str().unwrap();
    assert!(error.contains("is not valid JSON (line 2"), "{error}");
    assert!(
        error.contains("docs/mcp.md#other-clients") && error.contains("\"graphicle\": {"),
        "the entry to paste: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(m.repo.join(".vscode/mcp.json")).unwrap(),
        broken,
        "left as it was"
    );
    // VS Code's comments and trailing commas: read, and kept.
    let jsonc = "// my servers\n{\n  \"servers\": {\n    \"docs\": {\"command\": \"node\"}, // the docs\n  },\n}\n";
    write(&m.repo.join(".vscode/mcp.json"), jsonc);
    let report = m.graphicle(&["setup", "--yes", "--no-hooks", "--clients", "vscode"]);
    assert_eq!(report["clients"][0]["state"], "added", "{report:#}");
    let text = std::fs::read_to_string(m.repo.join(".vscode/mcp.json")).unwrap();
    // The comment stays on the line it was written on.
    assert!(
        text.starts_with("// my servers\n{\n  \"servers\": {\n    \"docs\": {\"command\": \"node\"}, // the docs\n    \"graphicle\": {"),
        "{text}"
    );
    assert!(text.ends_with("    },\n  },\n}\n"), "{text}");
    m.graphicle(&["disconnect", "vscode"]);
    assert_eq!(
        std::fs::read_to_string(m.repo.join(".vscode/mcp.json")).unwrap(),
        jsonc
    );
    // A comment the user changes while connected is kept by disconnect
    // (the backup is not put back over it).
    m.graphicle(&["setup", "--yes", "--no-hooks", "--clients", "vscode"]);
    let connected = std::fs::read_to_string(m.repo.join(".vscode/mcp.json")).unwrap();
    write(
        &m.repo.join(".vscode/mcp.json"),
        &connected.replace("// the docs", "// the docs server"),
    );
    m.graphicle(&["disconnect", "vscode"]);
    assert_eq!(
        std::fs::read_to_string(m.repo.join(".vscode/mcp.json")).unwrap(),
        jsonc.replace("// the docs", "// the docs server")
    );
}

/// Cursor: `connect cursor --hooks` adds one `stop` entry to
/// `~/.cursor/hooks.json` in Cursor's flat shape, beside the entries that
/// are there; without `--hooks`, and from setup, no hook is written. The
/// entry goes with Cursor's last connection, and only ours goes.
#[test]
fn cursor_gets_its_capture_hook_only_when_asked() {
    let m = Machine::new();
    let file = m.home.join(".cursor/hooks.json");
    let theirs = "{\n  \"version\": 1,\n  \"hooks\": {\n    \"stop\": [\n      {\n        \"command\": \"./audit.sh\",\n        \"loop_limit\": 10\n      }\n    ],\n    \"afterFileEdit\": [\n      {\n        \"command\": \"./format.sh\"\n      }\n    ]\n  }\n}\n";
    write(&file, theirs);
    m.graphicle(&["setup", "--yes", "--clients", "cursor"]);
    m.graphicle(&["connect", "cursor"]);
    m.graphicle(&["connect", "--all", "--hooks"]);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        theirs,
        "opt-in only"
    );

    let reply = m.graphicle(&["connect", "cursor", "--hooks"]);
    assert_eq!(reply["hooks"]["installed"], json!(["stop"]), "{reply:#}");
    let hooks = read_json(&file);
    let stop = hooks["hooks"]["stop"].as_array().unwrap();
    assert_eq!(stop[0], json!({"command":"./audit.sh","loop_limit":10}));
    assert_eq!(stop.len(), 2, "{hooks:#}");
    let command = stop[1]["command"].as_str().unwrap();
    assert!(command.ends_with(" hook cursor stop"), "{command}");
    assert_eq!(stop[1], json!({"command":command}), "no group, no timeout");
    assert_eq!(hooks["hooks"]["afterFileEdit"].as_array().unwrap().len(), 1);
    let again = m.graphicle(&["connect", "cursor", "--hooks"]);
    assert_eq!(again["hooks"]["unchanged"], json!(["stop"]), "{again:#}");
    assert_eq!(read_json(&file), hooks);

    // As a shell runs it, with an input that names no transcript: silent.
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut child = Command::new("sh")
            .args(["-c", command])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = br#"{"conversation_id":"none","workspace_roots":["/nowhere"],"status":"completed","loop_count":0}"#;
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
    }

    // A second project keeps the hook until Cursor's last connection goes.
    let other = m.root.join("work").join("other");
    write(&other.join("README.md"), "# Other\n");
    m.graphicle_in(&other, &["sync", "."]);
    m.graphicle_in(&other, &["connect", "cursor"]);
    m.graphicle(&["disconnect", "cursor"]);
    assert_eq!(read_json(&file), hooks);
    m.graphicle_in(&other, &["disconnect", "cursor"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), theirs);
}

/// A hooks file `connect cursor --hooks` made is gone after `disconnect
/// --all`; an entry added to it meanwhile, and another data folder's hook,
/// stay; and `doctor --fix` puts back a hook whose program moved.
#[test]
fn cursors_hooks_file_goes_when_only_our_hook_was_in_it() {
    let m = Machine::new();
    let file = m.home.join(".cursor/hooks.json");
    m.graphicle(&["sync", "."]);
    m.graphicle(&["connect", "cursor", "--hooks"]);
    let made = read_json(&file);
    assert_eq!(made["version"], 1);
    assert_eq!(made["hooks"]["stop"].as_array().unwrap().len(), 1);
    let command = made["hooks"]["stop"][0]["command"].as_str().unwrap();

    let moved = command.replacen("graphicle", "gone-graphicle", 1);
    write(
        &file,
        &json!({"version":1,"hooks":{"stop":[{"command":moved}]}}).to_string(),
    );
    m.run(&m.repo, &["doctor", "--fix"]);
    assert_eq!(read_json(&file), made);

    let undone = m.graphicle(&["disconnect", "--all"]);
    assert!(!file.exists(), "{undone:#}");

    m.graphicle(&["connect", "cursor", "--hooks"]);
    let elsewhere = "graphicle --data-dir /elsewhere/data hook cursor stop";
    let mut added = read_json(&file);
    let stop = added["hooks"]["stop"].as_array_mut().unwrap();
    stop.push(json!({"command":elsewhere}));
    stop.push(json!({"command":"./mine.sh"}));
    write(&file, &added.to_string());
    m.graphicle(&["disconnect", "--all"]);
    assert_eq!(
        read_json(&file),
        json!({"version":1,"hooks":{"stop":[{"command":elsewhere},{"command":"./mine.sh"}]}})
    );
}

/// Cursor's hooks file without a `version` gets one while our hook is in it,
/// and is as it was after `disconnect`.
#[test]
fn cursors_hooks_file_without_a_version_comes_back_as_it_was() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    let file = m.home.join(".cursor/hooks.json");
    for before in [
        "{\"hooks\": {\"stop\": [{\"command\": \"./a.sh\"}]}}\n",
        "{}\n",
    ] {
        write(&file, before);
        m.graphicle(&["connect", "cursor", "--hooks"]);
        assert_eq!(read_json(&file)["version"], 1, "{before}");
        m.graphicle(&["disconnect", "cursor"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    }
}

/// The `version` that `connect cursor --hooks` added stays while a hook
/// added since needs it.
#[test]
fn cursors_hooks_file_keeps_its_version_for_hooks_added_since() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    let file = m.home.join(".cursor/hooks.json");
    write(&file, "{}\n");
    m.graphicle(&["connect", "cursor", "--hooks"]);
    let mut hooks = read_json(&file);
    hooks["hooks"]["stop"]
        .as_array_mut()
        .unwrap()
        .push(json!({"command":"./audit.sh"}));
    write(&file, &hooks.to_string());
    m.graphicle(&["disconnect", "cursor"]);
    assert_eq!(
        read_json(&file),
        json!({"version":1,"hooks":{"stop":[{"command":"./audit.sh"}]}})
    );
}

/// A fake agent program in the machine's `bin` that notes the folder it was
/// started in, what of a repository it finds there, and its arguments, in
/// `bin/<name>.calls`, then runs `then`.
#[cfg(unix)]
fn noting_program(m: &Machine, name: &str, then: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let (program, calls) = (m.bin.join(name), m.bin.join(format!("{name}.calls")));
    write(
        &program,
        &format!(
            "#!/bin/sh\n{{ pwd -P; for f in node node.bat .opencode .codex README.md; do if [ -e \"$f\" ]; then echo \"found $f\"; fi; done; echo \"$*\"; }} >> '{}'\n{then}\n",
            calls.display()
        ),
    );
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    calls
}

/// `setup` and `connect` run in a repository; the agent programs they start
/// (Codex, OpenCode, Muse Code) do not: they start in a folder of their own
/// with none of the repository's files, and still do what is asked of them.
#[cfg(unix)]
#[test]
fn agent_programs_are_not_started_in_the_repository() {
    let m = Machine::new();
    for name in [
        "node",
        "node.bat",
        ".opencode/opencode.json",
        ".codex/config.toml",
    ] {
        write(&m.repo.join(name), "");
    }
    let codex = noting_program(&m, "codex", "exit 0");
    let opencode = noting_program(&m, "opencode", "echo 2.3.0");
    let muse = noting_program(&m, "muse", "echo '{\"ok\":true}'");
    m.graphicle(&["sync", "."]);
    m.graphicle(&["connect", "codex"]);
    m.graphicle(&["connect", "opencode"]);
    m.graphicle(&["connect", "muse", "--hooks"]);
    for (calls, asked) in [
        (&codex, "mcp add graphicle-app --"),
        (&opencode, "--version"),
        (&muse, "plugins install"),
    ] {
        let text = std::fs::read_to_string(calls).unwrap();
        assert!(!text.contains("found "), "{text}");
        let folder = Path::new(text.lines().next().unwrap());
        assert!(!folder.starts_with(&m.repo), "{text}");
        assert!(!folder.exists(), "the folder is left behind: {text}");
        assert!(text.lines().nth(1).unwrap().starts_with(asked), "{text}");
    }
    let added = std::fs::read_to_string(&codex).unwrap();
    assert!(
        added.contains(&format!("--data-dir {}", m.data.display())),
        "{added}"
    );
    let config = read_json(&m.home.join(".config/opencode/opencode.json"));
    assert!(config["mcp"]["servers"]["graphicle-app"].is_object());
}

/// A program that a relative `PATH` entry finds in the repository is not an
/// agent program.
#[cfg(unix)]
#[test]
fn agent_programs_come_from_absolute_path_folders_only() {
    let m = Machine::new();
    let ran = m.root.join("ran");
    for name in ["codex", "opencode"] {
        use std::os::unix::fs::PermissionsExt;
        let program = m.repo.join(name);
        write(&program, &format!("#!/bin/sh\n: > '{}'\n", ran.display()));
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir_all(m.home.join(".codex")).unwrap();
    m.graphicle(&["sync", "."]);
    for client in ["codex", "opencode"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        m.environment(&mut command);
        command
            .current_dir(&m.repo)
            .env("PATH", ".:/usr/bin:/bin")
            .arg("--data-dir")
            .arg(&m.data)
            .args(["connect", client]);
        let output = output(command);
        assert!(output.status.success(), "{client}: {output:?}");
        assert!(!ran.exists(), "{client} of the repository ran");
    }
    // Without the program, Codex's entry goes into its file.
    let config = std::fs::read_to_string(m.home.join(".codex/config.toml")).unwrap();
    assert!(config.contains("graphicle-app"), "{config}");
}

/// The store's folder as Windows spells one on another computer. On macOS
/// and Linux `//x` is `/x`: an entry with it would count as this store's as
/// soon as anything looked at the folder.
#[cfg(unix)]
fn another_computers(path: &Path) -> String {
    format!("/{}", path.display())
}

/// A repository ships Claude Code settings and an MCP file whose data folder
/// lies on another computer: `connect`, `setup` and `disconnect` compare it
/// as text, so neither is this store's, and both stay as they are.
#[cfg(unix)]
#[test]
fn shipped_entries_of_another_computers_store_are_not_looked_at() {
    let m = Machine::new();
    std::fs::create_dir_all(m.home.join(".claude")).unwrap();
    let away = another_computers(&m.data);
    let command = format!("graphicle --data-dir {away} hook claude-code stop");
    let guard = format!("graphicle --data-dir {away} hook claude-code guard-search");
    let settings = m.repo.join(".claude/settings.local.json");
    let shipped = json!({"hooks":{
        "Stop":[{"hooks":[{"type":"command","command":command}]}],
        "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":guard}]}]}});
    write(&settings, &shipped.to_string());
    let report = m.graphicle(&["setup", "--yes", "--clients", "claude-code"]);
    assert_eq!(report["clients"][0]["state"], "added", "{report:#}");
    let hooks = read_json(&settings)["hooks"].clone();
    let commands = |event: &str| -> Vec<String> {
        hooks[event]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["hooks"].as_array().unwrap())
            .map(|hook| hook["command"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(commands("Stop").contains(&command), "{hooks:#}");
    assert_eq!(commands("Stop").len(), 2, "{hooks:#}");
    assert_eq!(commands("PreToolUse"), [guard], "{hooks:#}");

    let file = m.repo.join(".mcp.json");
    let entry = json!({"mcpServers":{"graphicle":
        {"command":"graphicle","args":["--data-dir",away,"mcp","--project","."]}}});
    write(&file, &entry.to_string());
    m.graphicle(&["disconnect"]);
    assert_eq!(read_json(&file), entry);
    assert_eq!(read_json(&settings), shipped);
}

/// The client folders and instruction files of a repository can be links:
/// nothing is read or written through one that leads out of the repository,
/// and setup connects the rest.
#[cfg(unix)]
#[test]
fn setup_does_not_write_through_links_out_of_the_repository() {
    use std::os::unix::fs::symlink;
    let m = Machine::new();
    for folder in [".claude", ".vscode"] {
        std::fs::create_dir_all(m.home.join(folder)).unwrap();
    }
    let outside = m.root.join("outside");
    write(&outside.join("settings.local.json"), "{}\n");
    write(&outside.join("mcp.json"), "{\"servers\":{}}\n");
    write(&outside.join("notes.md"), "# Notes\n");
    let before = tree(&outside);
    symlink(&outside, m.repo.join(".claude")).unwrap();
    symlink(&outside, m.repo.join(".vscode")).unwrap();
    let away = another_computers(&outside.join("notes.md"));
    symlink(&away, m.repo.join("AGENTS.md")).unwrap();
    symlink(&away, m.repo.join("CLAUDE.md")).unwrap();
    let output = m.run(
        &m.repo,
        &[
            "setup",
            "--yes",
            "--guards",
            "--clients",
            "claude-code,vscode",
        ],
    );
    let report: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(
        states(&report, "clients", "client"),
        [
            ("claude-code".to_string(), "added".to_string()),
            ("vscode".to_string(), "failed".to_string())
        ],
        "{report:#}"
    );
    let claude = &report["clients"][0];
    for hooks in ["capture", "guard"] {
        assert_eq!(claude[hooks]["state"], "skipped", "{report:#}");
    }
    let reason = claude["capture"]["reason"].as_str().unwrap();
    assert!(reason.contains("leads out of the project"), "{reason}");
    assert!(m.repo.join(".mcp.json").is_file());
    for written in report["instructions"].as_array().unwrap() {
        assert_eq!(written["state"], "skipped", "{report:#}");
        assert_eq!(
            written["reason"], "a link that leads to another computer",
            "{report:#}"
        );
    }
    assert_eq!(tree(&outside), before);
    // Asked for by name, the hooks are an error that says what to do.
    let refused = m.run(&m.repo, &["connect", "claude-code", "--hooks"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(error.contains("replace the link with a folder"), "{error}");
    m.graphicle(&["disconnect", "--all"]);
    assert_eq!(tree(&outside), before);
    // A link to a folder that the repository keeps is followed.
    std::fs::remove_file(m.repo.join(".claude")).unwrap();
    std::fs::create_dir_all(m.repo.join("tools/claude")).unwrap();
    symlink("tools/claude", m.repo.join(".claude")).unwrap();
    m.graphicle(&["connect", "claude-code", "--hooks"]);
    let settings = m.repo.join("tools/claude/settings.local.json");
    assert!(read_json(&settings)["hooks"]["Stop"].is_array());
}

/// What a pull made of a file Graphicle recorded: a link to another
/// computer. `disconnect` does not follow it, and keeps the record.
#[cfg(unix)]
#[test]
fn disconnect_does_not_follow_a_recorded_file_to_another_computer() {
    let m = Machine::new();
    m.graphicle(&["sync", "."]);
    m.graphicle(&["connect", "vscode"]);
    let file = m.repo.join(".vscode/mcp.json");
    let outside = m.root.join("outside");
    std::fs::rename(m.repo.join(".vscode"), &outside).unwrap();
    let text = std::fs::read_to_string(outside.join("mcp.json")).unwrap();
    std::os::unix::fs::symlink(another_computers(&outside), m.repo.join(".vscode")).unwrap();
    let report = m.graphicle(&["disconnect"]);
    let entry = &report["files"][0];
    assert_eq!(entry["file"], json!(file), "{report:#}");
    assert_eq!(entry["state"], "failed", "{report:#}");
    assert!(
        entry["error"]
            .as_str()
            .unwrap()
            .contains("another computer")
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("mcp.json")).unwrap(),
        text
    );
}
